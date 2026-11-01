//! The owner-draw unified view `ItemListView` itself (the counterpart of Dolphin's
//! `KItemListView`).
//!
//! An owner-draw child window that replaces the native Win32 ListView: it paints the
//! [`ItemRoles`] supplied by [`ItemModel`](crate::application::item_model::ItemModel) on its own,
//! following the geometry of [`Layouter`]. This phase (#480 Phase C) covers **details-mode
//! painting and virtual scrolling**; selection management, wiring of the real data and the
//! replacement of the existing ListView are left to later phases.
//!
//! Design points:
//! - It keeps only a reference to the model (it does not materialize every item); on `WM_PAINT` it
//!   calls `ItemModel::data()` only for the visible rows returned by [`Layouter::visible_range`]
//!   and paints them (virtual scrolling).
//! - The scroll range is set on the standard scroll bar, in pixels, as "item count × row height".
//! - Painting goes to an off-screen compatible DC and is then transferred with `BitBlt` (double
//!   buffering).
//! - The DPI is obtained with `GetDpiForWindow`, and the layout and fonts are scaled by it.
//! - Dark/light uses the color [`Palette`] that matches the theme mode.

use crate::application::folder_compare::{CompareCriteria, FolderIndex};
use crate::application::item_model::{GroupKey, GroupSpan, IconRef, ItemModel, SortRole, SortSpec};
use crate::application::mark_pattern::MarkPatternSpec;
use crate::application::roles_updater::ViewportRange;
use crate::domain::file_system::FileItem;
use crate::domain::suspicious_name::display_safe;
use crate::presentation::components::info_tip::{
    self, InfoTip, InfoTipContent, TipPalette, TipThumbCache, TipThumbRequest,
};
use crate::presentation::components::specs::{
    DropDestination, DropEffectKind, ListDiff, ListDiffApplied, PendingDrop,
};
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::icon_helper;
use crate::presentation::itemviews::columns::{self, ColumnId};
use crate::presentation::itemviews::controller::{
    AccessibleSelect, InputOutcome, ItemListController, NavKey, accessible_select_keeps_single,
};
use crate::presentation::itemviews::layouter::{
    ColumnSpec, GridMetrics, GridSpot, GroupLayout, LayoutMetrics, LayoutMode, Layouter, Rect,
    RowKind,
};
use crate::presentation::itemviews::selection_manager::{
    ItemChanges, SelectionManager, SelectionSnapshot,
};
use crate::presentation::keyboard::binding;
use crate::presentation::motion::{self, FadeClock, HoverFade};
use crate::presentation::theme::{ColorTokens, Theme, ThemeMode};
use crate::presentation::windows::window_state::{
    CaptureUndo, FileOperationController, MarkMemoryController, WindowState,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::AlphaBlend;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_OVER, BACKGROUND_MODE, BLENDFUNCTION, BeginPaint, BitBlt, ClientToScreen,
    CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateRoundRectRgn, CreateSolidBrush,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FillRgn, FrameRect, HFONT,
    HGDIOBJ, HPEN, IntersectClipRect, PAINTSTRUCT, PS_SOLID, Polygon, Polyline, SRCCOPY,
    ScreenToClient, SelectClipRgn, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Accessibility::UiaRootObjectId;
use windows::Win32::UI::Controls::{
    HIMAGELIST, ILC_COLOR32, ILC_MASK, ILD_TRANSPARENT, ImageList_Create, ImageList_Destroy,
    ImageList_GetIcon, ImageList_ReplaceIcon, NMHDR, SetScrollInfo, SetWindowTheme, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    DragDetect, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE,
    TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
    VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DBLCLKS, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
    DestroyWindow, DrawIconEx, GA_ROOT, GWLP_USERDATA, GetAncestor, GetClassNameW, GetClientRect,
    GetCursorPos, GetDlgCtrlID, GetParent, GetWindowLongPtrW, HCURSOR, HICON, HMENU, IDC_ARROW,
    IDC_NO, IDC_SIZEWE, KillTimer, LoadCursorW, MoveWindow, OBJID_CLIENT, RegisterClassW,
    SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK,
    SB_TOP, SB_VERT, SCROLLINFO, SIF_ALL, SIF_PAGE, SIF_POS, SIF_RANGE, SW_HIDE, SW_INVALIDATE,
    SW_SHOW, ScrollWindowEx, SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED, WM_CONTEXTMENU, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_ERASEBKGND, WM_GETOBJECT, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NOTIFY, WM_PAINT,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE, WM_TIMER,
    WM_USER, WM_VSCROLL, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
    WS_VSCROLL, WindowFromPoint,
};
use windows::core::{PCWSTR, w};

mod accessible;
mod auto_hide;
mod autofit;
mod dnd;
mod gesture;
mod group_focus;
mod inline_edit;
mod input;
mod label_layout;
mod node_ops;
mod placeholder;
mod ports;
mod renderer;
mod rubber_band;
mod scroll_markers;
mod search_highlight;
mod selection_ops;
mod uia;
mod view_ops;

/// The flag is one per process, so tests that touch it serialize through an RAII guard (#1422).
#[cfg(test)]
pub(crate) use auto_hide::AutoHideGuard;
/// The process-wide flag of the automatic hiding of columns (#1422). The setting is applied from
/// `ViewSettingsController::apply_auto_hide_columns`.
pub use auto_hide::{auto_hide_columns_enabled, set_auto_hide_columns_enabled};
/// The flag is one per process, so tests that touch it serialize through an RAII guard (#1829).
#[cfg(test)]
pub(crate) use autofit::AutoFitGuard;
/// The process-wide flag of the always-on autofit (#1829). The setting is applied from
/// `ViewSettingsController::apply_auto_fit_columns`.
pub use autofit::{auto_fit_columns_enabled, set_auto_fit_columns_enabled};

#[cfg(test)]
pub(crate) use input::CursorWrapGuard;
/// The process-wide flag of whether ↑↓ wrap around to the opposite end at an end of the list
/// (#1482). The setting is applied at startup and on `SettingsChanged`.
pub use input::{cursor_wrap_enabled, set_cursor_wrap};

pub use placeholder::ViewPlaceholder;

// ---- Layout constants (logical pixel values at 96 DPI) ----
const ROW_HEIGHT: i32 = 20;
const HEADER_HEIGHT: i32 = 24;
const INDENT_PER_LEVEL: i32 = 16;
/// One side of the small icon.
const ICON_SIZE: i32 = 16;
/// Left and right padding of the text in a cell.
const CELL_PADDING: i32 = 4;
/// The width the sort indicator (▲/▼) reserves at the right end of a column (at 96 DPI): the
/// base width of the triangle (8) + the gap to the text (4). The active column pulls the right end
/// of its text inward by this amount (#540 Phase 2).
const SORT_INDICATOR_WIDTH: i32 = 12;
/// The width the ordinal of a secondary sort key (#1462) ("2", "3") reserves to the left of the
/// triangle (at 96 DPI): one digit + a gap. The column of a secondary key pulls the right end of
/// its text inward by this amount on top of that. The lower bound of autofit always allows for
/// this width, so that the ordinal is not truncated whenever a column becomes a secondary key.
const SORT_ORDINAL_WIDTH: i32 = 10;
/// One side of the checkbox glyph (at 96 DPI).
const CHECKBOX_SIZE: i32 = 13;
/// The corner radius of the backplate of selection and hover (at 96 DPI, #675).
///
/// Fluent's `ControlCornerRadius` is 4, but that is meant for the WinUI ListView with a 40px row
/// height; brought into this view with a 20px row height it is too round (checked on a real
/// machine). Explorer's measurement is 1px (almost square), where the roundness nearly
/// disappears. The value 2 takes the middle between the two, so that it keeps a Fluent-like
/// roundness without being too assertive at a low row height.
const BACKPLATE_RADIUS: i32 = 2;
/// How far the backplate is pulled inward from the left and right of a row (at 96 DPI, #675), so
/// that the rounded corners are not cut off at the row edge and the plate "floats inside the row".
/// It matches the measurement of Explorer's navigation pane (2px on the left).
const BACKPLATE_INSET: i32 = 2;
/// The number of rows to scroll per notch of the wheel.
const WHEEL_ROWS_PER_NOTCH: i32 = 3;
/// The opacity (0-255) of the fill of the selection rectangle of the rubber band (#838). As with
/// Explorer's selection rectangle, the accent color is laid on thinly enough that the enclosed
/// rows show through. The border is an opaque 1px.
const RUBBER_BAND_FILL_ALPHA: u8 = 48;

/// The modifier-key flags that come in the wparam of `WM_LBUTTONDOWN` (`MK_CONTROL` / `MK_SHIFT`).
/// The iIcon offset of a custom icon (a cloud SVG and the like). An iIcon at or above this value
/// points not into the system image list but at the `iIcon - CUSTOM_ICON_BASE`-th entry of
/// `custom_image_list`. It is large enough not to collide with the real indexes of the system list
/// (a few thousand at most).
///
/// The raw `iIcon` that the shell returns with `SHGFI_OVERLAYINDEX` carries the overlay index in
/// its upper 8 bits and so overlaps this value; the overlay is therefore carried around separately
/// from the index, as an [`IconRef`](crate::application::item_model::IconRef) (#898).
const CUSTOM_ICON_BASE: i32 = 1 << 24;

const MK_CONTROL_BIT: usize = 0x0008;
const MK_SHIFT_BIT: usize = 0x0004;

// The default width of a column (logical px at 96 dpi) has the column registry
// ([`columns::default_width`]) as its single source of truth (#887: the COL_*_WIDTH constants that
// were scattered around are gathered there with the removal of the Column enum). Here every one of
// Name/Size/Type/Modified/Location is looked up with `columns::default_width(id)`.

/// Returns the **canonical order** of the basic columns that the user can toggle in details mode
/// (#836). Toggling the visibility of a column keeps the column positions stable in this order
/// (the same behavior as Explorer). Name comes first and is mandatory. The "Location" column of the
/// search results (#653) is on a different axis from this set (it comes and goes automatically) and
/// so is not included. The sort order is defined by the column registry.
fn base_columns() -> Vec<ColumnId> {
    columns::toggleable_columns().collect()
}

/// The **canonical order** of the columns shown when there are no saved settings (#1105). It is
/// [`base_columns`] minus the columns that can be toggled but are hidden by default (the "Status"
/// column). Because the default visibility is kept apart from whether a column can be toggled, a
/// column can be "in the menu but not shown at first".
fn default_visible_columns() -> Vec<ColumnId> {
    columns::default_columns().collect()
}

/// The grip width for dragging a column header border (per side, at 96 DPI, #834). When the cursor
/// is within this distance of the right end of a column, the border counts as "grabbed" and a
/// resize starts (a hit test comparable to Explorer's).
const COL_RESIZE_GRIP: i32 = 5;
/// The lower bound of the width to which a column can be shrunk by dragging (at 96 DPI, #834). It
/// keeps a column from disappearing at a width of 0 or less.
/// **Only the name column uses a different lower bound** ([`col_min_width`]).
const COL_MIN_WIDTH: i32 = 40;

/// The lower bound of the width to which column `column` can be shrunk (device px, #1911).
///
/// For the name column it is [`renderer::name_col_min_width`] (the fixed part + the minimum text
/// width); for the other columns it is [`COL_MIN_WIDTH`] scaled. The left edge of the name cell
/// starts further inward by the checkbox and the icon, so applying the same lower bound as a column
/// whose text starts at the left edge would crush the text rectangle.
///
/// **This is the one place that looks up the lower bound of each column**, and it is called from
/// the three routes through which a width enters: dragging ([`update_column_resize`]), applying a
/// saved value ([`apply_width_overrides`]) and autofit ([`autofit`]). If the definition of the
/// lower bound split per route, fixing only one of them would go unnoticed.
fn col_min_width(column: ColumnId, dpi: u32) -> i32 {
    if column == columns::NAME {
        renderer::name_col_min_width(dpi)
    } else {
        (COL_MIN_WIDTH * dpi as i32 / 96).max(1)
    }
}

// ---- Cell dimensions of the grid (large icon) display (at 96 DPI, #535 / #883) ----
//
// The side of the thumbnail frame changes with the tier ([`IconSize`]), so there is no constant
// for it; [`IconSize::thumb_px`] returns it. The cell dimensions are also derived from the frame
// ([`IconSize::cell_width`] / [`IconSize::cell_height_px`]), so what follows defines only the
// margins taken around the frame. At the medium size they match the implementation values of
// #535 (frame 96, cell width 120).
//
// **Only the height of the label area is not a constant** (#1624). It is one line of the font, and
// the line height changes with the type ramp (#670) and the font the user specifies. A constant at
// 96 DPI multiplied by the DPI cannot follow once the line height changes — indeed 34px, which
// was two lines of the font at the time of #535 (line height 15px), no longer fit Body 14px (line
// height 19px), and a wrapped name was cut off vertically at the bottom of the frame. The measured
// line height ([`crate::presentation::text_draw::line_height`]) is carried around by
// [`ViewState::label`], and the label frame, the cell height and the `EDIT` of the inline rename
// are derived from it.
/// The margin on the left and right of the thumbnail frame (per side).
const GRID_CELL_SIDE_PADDING: i32 = 12;
/// The margin at the top of the thumbnail frame.
const GRID_CELL_TOP_PADDING: i32 = 8;
/// The margin at the bottom of the label area.
const GRID_CELL_BOTTOM_PADDING: i32 = 6;
/// The gap between the thumbnail frame and the file name label.
const GRID_THUMB_LABEL_GAP: i32 = 4;

const CLASS_NAME: PCWSTR = w!("NextFilerItemListView");
static CLASS_ONCE: Once = Once::new();

// ---- Custom WM_NOTIFY notification codes to the parent ----
//
// The owner-draw view composes its own counterparts of the native ListView's `LVN_BEGINSCROLL` /
// `LVN_ENDSCROLL` and sends them to the parent. This is the contract by which the parent (the main
// window in the real application, a demo host in the Phase E verification) drives the pause /
// resume / update_viewport of the visible-range role resolution ([roles_updater]). The parent
// branches on `NMHDR.code`, and the latest visible range is read with
// [`ItemListView::viewport_range`].
//
// The system's `NM_*` / `LVN_*` are high codes at or above 0xFFFFFE00, so these low custom values
// do not collide with them.
//
// [roles_updater]: crate::application::roles_updater
/// Scrolling started (the first scroll operation). The parent stops submitting new role
/// resolutions (pause).
pub const ILVN_SCROLL_BEGIN: u32 = 0x1B00;
/// Scrolling stopped (no operation for a fixed time). The parent resubmits with the current
/// visible range (resume).
pub const ILVN_SCROLL_END: u32 = 0x1B01;
/// The visible range changed (while scrolling, on resize). The parent calls `update_viewport` with
/// the current visible range.
pub const ILVN_VIEWPORT_CHANGED: u32 = 0x1B02;
/// In tree mode a node was expanded but its children are not loaded yet. The parent takes out the
/// node handle with [`ItemListView::take_pending_expand`], fetches the children and returns them
/// with [`ItemListView::set_children`] (lazy populate).
pub const ILVN_EXPAND_NEEDED: u32 = 0x1B03;
/// This view gained keyboard focus (`WM_SETFOCUS`). The counterpart of the native ListView's
/// `NM_SETFOCUS`. The parent switches the active pane by the `idFrom` of the sender and updates
/// its focus tracking.
pub const ILVN_GOT_FOCUS: u32 = 0x1B04;
/// The focused row was activated (double-click or Enter). The counterpart of the native
/// ListView's `NM_DBLCLK` / `NM_RETURN`. The parent reads the target row with
/// [`ItemListView::focused_index`] and enters the folder, enters the archive or runs the file.
///
/// The double-click route is limited to the content panes (List / Grid), but **the Enter route is
/// independent of the mode**, so a tree-mode view sends it too. `treeview_notify_handler` does not
/// handle this code, so it passes through (entering a tree node is done by
/// `ILVN_TREE_SELECTION_CHANGED`).
pub const ILVN_ITEM_ACTIVATED: u32 = 0x1B05;
/// Backspace was pressed. The counterpart of the native ListView's `LVN_KEYDOWN`(VK_BACK). While
/// searching the parent trims the end of the query; otherwise it moves to the parent folder.
pub const ILVN_BACKSPACE: u32 = 0x1B06;
/// In tree mode the selected node changed by a user operation (a click, an arrow key). The
/// counterpart of the native TreeView's `TVN_SELCHANGEDW`. The parent reads the target node with
/// [`ItemListView::selected_node`], looks up the VirtualPath in `item_map` and navigates. It is
/// not sent by the programmatic [`ItemListView::select_node`] (to prevent a navigation loop).
pub const ILVN_TREE_SELECTION_CHANGED: u32 = 0x1B07;

/// In tree mode the expanded/collapsed state changed by a user operation (#537). The parent makes
/// the tree-watching watcher follow the current expanded state again (it stops watching the
/// collapsed nodes).
pub const ILVN_TREE_EXPANSION_CHANGED: u32 = 0x1B08;

/// The target of the commands changed (#677). The parent updates which buttons of the command bar
/// are enabled.
///
/// It is sent only when "the **presence** of the target that `Pane::get_selected_items` picks up
/// changed", not "every time the selection changes". The basis of the decision is derived from
/// [`ViewState`] after every message and compared with the previous one, so even if the routes that
/// change the selection grow, no notification is missed (the sending side holds no state to
/// remember).
///
/// The derivation is independent of the mode, so **a tree-mode view sends it too** (a click or an
/// arrow key changes the selection summary). `treeview_notify_handler` does not handle this code,
/// so it passes through.
pub const ILVN_COMMAND_TARGET_CHANGED: u32 = 0x1B0B;

/// Internal D&D (#587). A drop was confirmed in the source view. The parent takes the confirmed
/// information (destination view / coordinates / operation kind) from the view of the sender
/// (`idFrom`) with [`ItemListView::take_pending_drop`], resolves the selected items and merges into
/// the transfer (`submit_transfer`).
pub const ILVN_DROP: u32 = 0x1B09;

/// Notifies the parent that a click on a column header raised a sort request (#540 Phase 2).
/// The parent takes the confirmed [`SortSpec`] with [`ItemListView::take_pending_sort`] and drives
/// the sort (synchronous in PR-1, a background job in PR-2).
pub const ILVN_HEADER_CLICK: u32 = 0x1B0A;

/// The column widths were changed and confirmed by dragging a header (#834). The parent takes the
/// confirmed column width map from the sender view with
/// [`ItemListView::take_pending_column_widths`] and saves it to the `ViewProperties.column_widths`
/// of the active folder (the #478 route).
pub const ILVN_COLUMN_RESIZED: u32 = 0x1B0C;

/// The inline rename (#899) was confirmed. The parent takes `(display index, new name)` from the
/// sender view with [`ItemListView::take_pending_rename`] and feeds it into the existing rename job
/// route (including the Undo registration). It is not sent for no change, empty input or `Esc`.
pub const ILVN_RENAME_COMMIT: u32 = 0x1B0D;

/// The display tier (display mode + icon size) changed with Ctrl+wheel (#883). The parent takes the
/// confirmed `(ViewMode, IconSize)` from the sender view with
/// [`ItemListView::take_pending_icon_size`], updates and resubmits the thumbnail generation gate,
/// and saves it to `ViewProperties` (the #478 route). The tree (left pane) has no tier and so does
/// not send it.
pub const ILVN_ICON_SIZE_CHANGED: u32 = 0x1B0F;

/// The drag dwelled on a folder row, so the screen should move to that folder (spring-loaded
/// folders, #902). The parent takes the display index of the destination from the sender view with
/// [`ItemListView::take_pending_spring`] and feeds it into the same folder-entry route as a
/// double-click. The tree completes it by expanding (#590), so it does not send this code.
pub const ILVN_SPRING_NAVIGATE: u32 = 0x1B0E;

/// Expanding or collapsing a group heading **changed the visible set and the display order**
/// (#880). The parent rebuilds the visible set of `roles_updater` in the new display order and
/// resubmits the visible range.
///
/// [`ILVN_VIEWPORT_CHANGED`] is not enough. That one is the notification "scrolled with the same
/// order", for which the parent calls only `update_viewport`. The position in `entry.items` is used
/// as is as the visible index in the selection of what to resolve, so if it is not updated when the
/// order changes, the rows on screen and the resolution targets drift apart. A change of the group
/// criterion from the menu makes the parent (`ViewSettingsController`) call the same resync
/// directly, so this code is the entry for the collapse operation that completes inside the view.
pub const ILVN_GROUP_CHANGED: u32 = 0x1B10;

/// The middle button was released over a row (#1418). The parent opens that folder in a new
/// background tab.
///
/// The way to take out the target row **splits by mode**: List/Grid use
/// [`ItemListView::take_pending_middle_click`] (the display index), the tree uses
/// [`ItemListView::take_pending_middle_click_node`] (the node handle). Even if the tree side
/// returned a display index, the parent could not look up `item_map` (its key is the node handle),
/// so it is split the same way as `take_pending_rename` / `take_pending_rename_node` of the inline
/// rename.
///
/// It is not sent for a middle click that hit no row (the margin is no target).
pub const ILVN_MIDDLE_CLICK: u32 = 0x1B11;

/// A tree node was left-clicked **with a modifier key** (#1468). What to do is held by the
/// [`ModifierClickAction`] that [`ItemListView::take_pending_modifier_click_node`] returns
/// (`Alt` = a new background tab / `Ctrl` = the other pane).
///
/// **Tree mode only.** `Ctrl+click` in List/Grid toggles the selection (multi-select), and the tree
/// has no such thing ([`input::handle_click`] drops `ctrl`/`shift` in the tree branch), so the
/// modifier keys are free only in the tree.
///
/// It is kept apart from [`ILVN_MIDDLE_CLICK`] because it comes from a different message (this one
/// is the click confirmation on `WM_LBUTTONDOWN`, that one is `WM_MBUTTONUP`) and the number of
/// intents it carries differs. The merge point for where to open
/// (`tab_ops::open_path_in_background_tab` / `NavigationController::open_path_in_other_pane`) is
/// shared.
pub const ILVN_TREE_MODIFIER_CLICK: u32 = 0x1B13;

/// The "where to open" that [`ILVN_TREE_MODIFIER_CLICK`] carries (#1468).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierClickAction {
    /// `Alt+click`: open in a new background tab of the active pane (the same as a middle click).
    BackgroundTab,
    /// `Ctrl+click`: open in the other pane. With a single-pane display, switch to two panes first
    /// and then open (#1496).
    OtherPane,
}

/// Decides "where to open" from the pressed state of the modifier keys (#1468). If neither applies
/// it is `None`, and the caller falls back to the normal click handling (selection = navigate).
///
/// **If both are pressed it is `None`.** Whichever were preferred would misfire for some user, so
/// the ambiguous combination is treated the same as no modifier key, and the click is intercepted
/// only when the intent is settled. `Shift` is not looked at — the tree has no range selection, so
/// pressing it does not change the meaning.
pub(crate) fn modifier_click_action(ctrl: bool, alt: bool) -> Option<ModifierClickAction> {
    match (ctrl, alt) {
        (true, false) => Some(ModifierClickAction::OtherPane),
        (false, true) => Some(ModifierClickAction::BackgroundTab),
        _ => None,
    }
}

/// A blank area of the content pane (a region with no rows) was double-clicked (#1506). The parent
/// moves to the parent folder only when the setting `[navigation] blank_double_click_go_up` is on.
///
/// It is **exclusive** with [`ILVN_ITEM_ACTIVATED`], and which of the two is sent is decided in
/// one place by [`input::dblclick_action`]. Whether a spot is blank is left to
/// [`Layouter::hit_test`](crate::presentation::itemviews::layouter::Layouter::hit_test), so the
/// definition of "a place where pressing selects no row" — the blank to the right of the total
/// column width, the area past the last cell of the grid — automatically agrees with the selection
/// operations.
///
/// It carries no target (there is no row in a blank area), so it has no `take_pending_*`.
pub const ILVN_BLANK_DBLCLK: u32 = 0x1B12;

/// ← (no modifier key) was pressed in the details display without groups (#1482). The parent looks
/// at the setting (`[navigation] side_arrow_go_up`) and the position of the pane and decides
/// whether to use it for "to the parent folder". The view holds no config, so it sends only the
/// fact that the key was pressed (`lparam` is unused).
pub const ILVN_LEFT_ARROW: u32 = 0x1B14;

/// → (no modifier key) was pressed in the details display without groups (#1482). It is handled
/// the same as [`ILVN_LEFT_ARROW`].
pub const ILVN_RIGHT_ARROW: u32 = 0x1B15;

/// The thumbnail to accompany the info tip (#1435) is not at hand and should be made. The parent
/// takes `(display index, stable ID)` from the sender view with
/// [`ItemListView::take_pending_tip_thumbnail`] and submits a generation job for the tip. The
/// result is returned with [`ItemListView::apply_tip_thumbnail`]. The view knows neither the job
/// nor the resolution layer (as with the grid thumbnails, the submission is the job of the parent's
/// `RolesController`).
pub const ILVN_TIP_THUMBNAIL_WANTED: u32 = 0x1B16;

// ---- Private messages between views for the internal D&D (#587) ----
//
// The source view sends them to the target view directly under the cursor while it holds the mouse
// capture. They flow only among windows of the same window class, so they do not collide in the
// `WM_USER` range. `lparam` is the client coordinates of the target view (`MAKELPARAM(x, y)`).
/// A drag is passing over the view. The target decides the drop destination from the coordinates
/// and updates the highlight.
const ILVM_DRAG_OVER: u32 = WM_USER + 0x100;
/// A drag left the view / ended. The target clears the highlight.
const ILVM_DRAG_LEAVE: u32 = WM_USER + 0x101;

/// A request to finish the inline rename (#899). The subclass of the overlaid EDIT **posts it to
/// its own view** on `Enter` / `Esc` / `Tab` / loss of focus (`wparam != 0` commits, 0 cancels.
/// `lparam` is the continue request of `Tab`: `0` = do not move / positive = next row / negative =
/// previous row, #1453). A buffer so that the EDIT is not destroyed inside its own message handler.
const ILVM_INLINE_FINISH: u32 = WM_USER + 0x102;

/// Cursor movement to the start/end (#1390). It is **posted to its own view** so that command
/// handlers such as `Ctrl+Home` / `Ctrl+End` can call it while still borrowing `WindowState` (a
/// synchronous call would re-enter through the parent notification). `wparam` is bit0 = to the end
/// (to the start if 0), bit1 = extend the range (the equivalent of Shift). `lparam` is unused. It
/// goes through the same `input::apply_nav` / `notify_after_key_nav` as a real key press (Home/End
/// of `WM_KEYDOWN`) (`input::handle_edge_nav` receives it).
const ILVM_NAV_EDGE: u32 = WM_USER + 0x103;

/// Builds the `wparam` of [`ILVM_NAV_EDGE`]. The sender (`post_nav_edge`) and the tests go through
/// this, and together with the receiving [`decode_nav_edge`] it keeps the assignment of the bits in
/// one place.
fn encode_nav_edge(to_end: bool, extend: bool) -> WPARAM {
    WPARAM((to_end as usize) | ((extend as usize) << 1))
}

/// The inverse of [`encode_nav_edge`]. Returns `(to_end, extend)`.
fn decode_nav_edge(wparam: WPARAM) -> (bool, bool) {
    (wparam.0 & 0x1 != 0, wparam.0 & 0x2 != 0)
}

/// The drop destination highlight state of the internal D&D (#587). It is set while a drag is over
/// this view.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum DropHighlight {
    /// No highlight.
    #[default]
    None,
    /// Emphasizes the row (folder / tree node) at display order `index` as the drop destination.
    Row(usize),
    /// Emphasizes the whole view (= the directory currently displayed) as the drop destination.
    View,
    /// Draws an insertion line at the **border** of the row at display order `row` (drag-and-drop
    /// reordering of Pinned, #1899). If `below` is true it is the bottom edge of that row,
    /// otherwise the top edge. It points **between rows**, not at a row itself, so the frame of
    /// `Row` cannot express it (the frame means "drop into this row").
    Insertion { row: usize, below: bool },
}

/// Updates the drop destination highlight / auto-scroll of the external D&D (#588). The external
/// `IDropTarget`
/// ([`external_drop_target`](crate::presentation::itemviews::external_drop_target)) calls it from
/// `DragOver`. It drives the target view with the same private messages as the internal D&D.
/// `(x, y)` are the client coordinates of the target view. `droppable` is whether that position can
/// be dropped on (the auto-scroll at the edge runs even when it cannot, so it is called every time
/// during `DragOver` regardless of the answer, #590).
pub fn send_external_drag_over(view: HWND, x: i32, y: i32, droppable: bool) {
    unsafe {
        SendMessageW(
            view,
            ILVM_DRAG_OVER,
            Some(WPARAM(droppable as usize)),
            Some(LPARAM(dnd::pack_point(x, y))),
        );
    }
}

/// Clears the drop destination highlight of the external D&D (#588). Called when `DragLeave` /
/// `Drop` completes.
pub fn send_external_drag_leave(view: HWND) {
    unsafe {
        SendMessageW(view, ILVM_DRAG_LEAVE, None, None);
    }
}

/// Whether the internal D&D (#587) is in progress (process-global). The Esc handler of the key
/// filter refers to it to decide "Esc during a drag only aborts the drag and shows no quit
/// confirmation". It assumes a single UI thread, but it crosses routes, so it is held in an
/// `AtomicBool`.
static DRAG_IN_PROGRESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the internal D&D (#587) is in progress.
pub fn is_drag_in_progress() -> bool {
    DRAG_IN_PROGRESS.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_drag_in_progress(active: bool) {
    DRAG_IN_PROGRESS.store(active, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a rubber band (#838) is in progress (process-global). It plays the same role as
/// [`DRAG_IN_PROGRESS`]: the Esc handler of the key filter refers to it to decide "Esc during a
/// drag only aborts and **shows no quit confirmation**". The filter (`keyboard::navigation`) runs
/// before the view's `WM_KEYDOWN`, so the Esc branch inside the view alone cannot stop the quit
/// confirmation.
static RUBBER_BAND_IN_PROGRESS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether a rubber band (#838) is in progress.
pub fn is_rubber_band_in_progress() -> bool {
    RUBBER_BAND_IN_PROGRESS.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_rubber_band_in_progress(active: bool) {
    RUBBER_BAND_IN_PROGRESS.store(active, std::sync::atomic::Ordering::Relaxed);
}

/// The handle of the cursor to show during the internal D&D (process-global). `0` is unset. During
/// a drag, when the window under the cursor (either the source or the target) receives
/// `WM_SETCURSOR`, it sets this again to keep the class cursor from overwriting it. It is updated
/// by `apply_drag_cursor` and returned to `0` on finish/abort.
static DRAG_CURSOR: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn set_global_drag_cursor(cursor: Option<HCURSOR>) {
    DRAG_CURSOR.store(
        cursor.map_or(0, |c| c.0 as isize),
        std::sync::atomic::Ordering::Relaxed,
    );
}

fn global_drag_cursor() -> Option<HCURSOR> {
    let v = DRAG_CURSOR.load(std::sync::atomic::Ordering::Relaxed);
    if v == 0 {
        None
    } else {
        Some(HCURSOR(v as *mut std::ffi::c_void))
    }
}

thread_local! {
    /// Cache of the cursor for the copy operation (arrow + frame + "+" badge). `0` is not yet
    /// created.
    static COPY_CURSOR: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    /// Cache of the cursor for the move operation (arrow + frame badge, no symbol). `0` is not yet
    /// created. The stock `IDC_ARROW` is not shown during a drag, so a self-made composite cursor
    /// is used (#587).
    static MOVE_CURSOR: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// The ID of the `SetTimer` that detects that scrolling has stopped.
const SCROLL_END_TIMER_ID: usize = 1;
/// The delay (milliseconds) from the last scroll operation until `ILVN_SCROLL_END` is sent.
const SCROLL_END_DELAY_MS: u32 = 120;
/// The ID of the `SetTimer` for the auto-scroll when hovering at a view edge during a drag (#590).
const AUTOSCROLL_TIMER_ID: usize = 2;
/// The repeat interval (milliseconds) of the auto-scroll.
const AUTOSCROLL_INTERVAL_MS: u32 = 80;
/// The ID of the `SetTimer` for spring-loading when hovering over a folder during a drag
/// (#590 tree expansion / #902 list navigation).
const SPRING_TIMER_ID: usize = 3;
/// The delay (milliseconds) from when a drag dwells on a folder until spring-loading fires. The
/// value is defined in [`constants::drag::SPRING_DELAY_MS`], shared with the auto-switch of the tab
/// bar (#1498).
///
/// [`constants::drag::SPRING_DELAY_MS`]: crate::presentation::constants::drag::SPRING_DELAY_MS
const SPRING_DELAY_MS: u32 = crate::presentation::constants::drag::SPRING_DELAY_MS;
/// The ID of the `SetTimer` that waits to show the info tip (#896).
const INFOTIP_TIMER_ID: usize = 4;
/// The delay (milliseconds) from hovering a row until the info tip is shown. It is set so as not to
/// show one on a row that was merely passed over, and to a wait about the same as Explorer's
/// infotip.
const INFOTIP_DELAY_MS: u32 = 500;
/// The ID of the `SetTimer` that dismisses the info tip automatically (#896).
const INFOTIP_AUTOPOP_TIMER_ID: usize = 5;
/// The time (milliseconds) from showing the info tip until it is dismissed automatically.
///
/// The tip is a topmost popup, so if it were left showing it would remain on screen even after
/// switching to another application. `WM_MOUSELEAVE` does not come unless the mouse moves, so it
/// is folded away by time, as the native tooltip does.
const INFOTIP_AUTOPOP_MS: u32 = 8000;
/// The ID of the `SetTimer` that advances the hover fade (#682). It is set only while a fade is in
/// progress.
const HOVER_FADE_TIMER_ID: usize = 6;

/// The ID of the `SetTimer` for the debounce of the always-on autofit (#1829). It waits for
/// [`autofit::DEBOUNCE_MS`] of quiet after the content or the column configuration changed and then
/// refits all columns. It is counted again at every re-arm, so it does not fire while batches of
/// the streaming enumeration continue.
const AUTOFIT_TIMER_ID: usize = 7;

/// The display mode of the view.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ViewMode {
    /// The details list (header + multiple columns + checkboxes).
    List,
    /// The hierarchical tree (no header, one name column, indent + expand toggle). The counterpart
    /// of the current left-pane TreeView.
    Tree,
    /// The grid (large icons/thumbnails). No header, multiple columns, the file name under the
    /// cell (#535). A mode for the content pane that shows the same content as `List` (the
    /// contents of a directory) with a different geometry.
    Grid,
}

impl ViewMode {
    /// The stable string by which the display mode of the content pane is persisted to config
    /// (#535; `ViewProperties.view_mode` of #478). An explicit mapping, so that the persisted
    /// format is not dragged along by a rename of the enum (the same policy as
    /// `SortRole::as_config_str` of
    /// #478). `Tree` is for the left pane only and outside the folder settings, so it has no mapping
    /// (`None`).
    pub fn as_config_str(self) -> Option<&'static str> {
        match self {
            ViewMode::List => Some("details"),
            ViewMode::Grid => Some("grid"),
            ViewMode::Tree => None,
        }
    }

    /// Maps a config string ("details" / "grid") to the display mode of the content pane (#535).
    /// An unknown value is `None` (the caller falls back to the hard-coded default = the details
    /// display).
    pub fn from_config_str(s: &str) -> Option<ViewMode> {
        match s {
            "details" => Some(ViewMode::List),
            "grid" => Some(ViewMode::Grid),
            _ => None,
        }
    }

    /// Whether multiple items can be selected. The tree always has a single selection; the list
    /// (List / Grid) can select multiple items.
    ///
    /// Both the contract published to assistive technology (`MULTISELECTABLE` of MSAA /
    /// `CanSelectMultiple` of UIA) and [`Self::accepts_accessible_select`], which refuses requests
    /// in line with that contract, read this.
    pub fn selects_multiple(self) -> bool {
        self != ViewMode::Tree
    }

    /// Whether to accept a selection request from assistive technology (MSAA `accSelect` / UIA
    /// `SelectionItemPattern`) (#2238).
    ///
    /// In a mode that cannot select multiple items (the tree), it refuses a request whose result
    /// would not fit in a single selection. The entry points of MSAA and UIA both call only this.
    /// If the mode check were written per entry point, only one of them would fall out of the
    /// contract (in #2238 only UIA's `AddToSelection` refused, and MSAA's `ADDSELECTION` could make
    /// a 2-item selection).
    pub fn accepts_accessible_select(
        self,
        sel: &SelectionManager,
        index: usize,
        req: AccessibleSelect,
    ) -> bool {
        self.selects_multiple() || accessible_select_keeps_single(sel, index, req)
    }
}

/// The icon size tier of the grid display (#883). It corresponds to Explorer's "Medium / Large /
/// Extra large icons".
///
/// There is no tier for "Small icons". The details display of this view ([`ViewMode::List`]) is a
/// list of 16px icons + one line and carries the information density equivalent to Explorer's small
/// icons; in the [`Ladder`] too, the details display connects below the medium size as the smallest
/// tier.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum IconSize {
    /// Medium (thumbnail frame 96px). The default size, continuing from #535.
    #[default]
    Medium,
    /// Large (thumbnail frame 144px).
    Large,
    /// Extra large (thumbnail frame 192px).
    ExtraLarge,
}

impl IconSize {
    /// All tiers in ascending size. It makes the menu construction and the tier stepping of the
    /// wheel look at the same order.
    pub const ALL: [IconSize; 3] = [IconSize::Medium, IconSize::Large, IconSize::ExtraLarge];

    /// One side of the thumbnail/large icon frame (logical px at 96 DPI).
    ///
    /// Medium equals the generation request size of #534
    /// ([`DEFAULT_THUMBNAIL_SIZE`](crate::infrastructure::thumbnail::DEFAULT_THUMBNAIL_SIZE) = 96)
    /// and is drawn at 1:1 at 100% DPI. Large/Extra large are 1.5 and 2 times that.
    pub fn thumb_px(self) -> i32 {
        match self {
            IconSize::Medium => 96,
            IconSize::Large => 144,
            IconSize::ExtraLarge => 192,
        }
    }

    /// The width of one grid cell (at 96 DPI). A margin of [`GRID_CELL_SIDE_PADDING`] is taken on
    /// each of the left and right of the thumbnail frame. At medium it matches the implementation
    /// value 120 of #535.
    pub fn cell_width(self) -> i32 {
        self.thumb_px() + GRID_CELL_SIDE_PADDING * 2
    }

    /// The height of one grid cell (**real px after scaling**). It is top margin + thumbnail frame
    /// + gap + label area + bottom margin, and the label area is one line of the measured font
    /// (`LabelLayout::line_height`, #1624).
    ///
    /// Only this one does not return a value at 96 DPI, because the line height cannot be derived
    /// by multiplying by the DPI ([`ViewState`] measures it with
    /// [`crate::presentation::text_draw::line_height`] and hands it out). **Taking it as an
    /// argument makes the compiler catch every place that has to follow the cell height — the
    /// scroll range, the hit test, the block height of a group.** The label area is fixed at one
    /// line regardless of the tier (as in Explorer, only the frame grows).
    pub fn cell_height_px(self, dpi: u32, label_line_height: i32) -> i32 {
        let scale = |v: i32| v * dpi as i32 / 96;
        scale(GRID_CELL_TOP_PADDING)
            + scale(self.thumb_px())
            + scale(GRID_THUMB_LABEL_GAP)
            + label_line_height.max(1)
            + scale(GRID_CELL_BOTTOM_PADDING)
    }

    /// The stable string by which the icon size tier is persisted to config (#883; the
    /// `ViewProperties.icon_size` of #478). An explicit mapping, so that the persisted format is
    /// not dragged along by a rename of the enum (the same policy as `ViewMode::as_config_str`).
    pub fn as_config_str(self) -> &'static str {
        match self {
            IconSize::Medium => "medium",
            IconSize::Large => "large",
            IconSize::ExtraLarge => "extra-large",
        }
    }

    /// Maps a config string to the icon size tier (#883). An unknown value is `None` (the caller
    /// falls back to the hard-coded default = the medium size).
    pub fn from_config_str(s: &str) -> Option<IconSize> {
        IconSize::ALL.into_iter().find(|v| v.as_config_str() == s)
    }
}

/// The display tiers walked with Ctrl+wheel (#883). Following Explorer, it is a single straight
/// ladder with the details display as the lowest rung and the three icon size tiers continuing
/// above it.
///
/// The separate settings of display mode and icon size are folded into one order because, from the
/// user's point of view, they are a single operation: "turning the wheel makes the display
/// gradually larger/smaller". It clamps at both ends (it does not wrap around).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Ladder {
    /// The details display ([`ViewMode::List`]). The lowest rung of the ladder.
    Details,
    /// Each icon size tier of the grid display ([`ViewMode::Grid`]).
    Grid(IconSize),
}

impl Ladder {
    /// All tiers in ascending size (details → medium → large → extra large).
    const STEPS: [Ladder; 4] = [
        Ladder::Details,
        Ladder::Grid(IconSize::Medium),
        Ladder::Grid(IconSize::Large),
        Ladder::Grid(IconSize::ExtraLarge),
    ];

    /// Finds the tier from the current display mode and icon size. `Tree` is outside the ladder
    /// (`None`).
    pub fn of(mode: ViewMode, icon_size: IconSize) -> Option<Ladder> {
        match mode {
            ViewMode::List => Some(Ladder::Details),
            ViewMode::Grid => Some(Ladder::Grid(icon_size)),
            ViewMode::Tree => None,
        }
    }

    /// Moves the tier by `steps` tiers (positive enlarges, negative shrinks). It clamps at both
    /// ends, so turning further at an end returns the same tier (a no-op can be detected by
    /// comparing with `==`).
    pub fn shifted(self, steps: i32) -> Ladder {
        let current = Ladder::STEPS.iter().position(|s| *s == self).unwrap_or(0) as i32;
        let last = Ladder::STEPS.len() as i32 - 1;
        Ladder::STEPS[current.saturating_add(steps).clamp(0, last) as usize]
    }

    /// The display mode this tier stands for.
    pub fn view_mode(self) -> ViewMode {
        match self {
            Ladder::Details => ViewMode::List,
            Ladder::Grid(_) => ViewMode::Grid,
        }
    }

    /// The icon size this tier stands for. The details tier has no grid size, so the previous size
    /// is passed as `current` and kept as it is (the size does not change when going down to the
    /// details display and coming back).
    pub fn icon_size(self, current: IconSize) -> IconSize {
        match self {
            Ladder::Details => current,
            Ladder::Grid(size) => size,
        }
    }
}

// ============================================================
// Colors
// ============================================================

/// The set of drawing colors switched between dark/light (`COLORREF` = 0x00BBGGRR).
#[derive(Clone, Copy)]
struct Palette {
    /// Body background.
    bg: COLORREF,
    /// Row text.
    text: COLORREF,
    /// Header background.
    header_bg: COLORREF,
    /// Header text.
    header_text: COLORREF,
    /// Divider lines (the bottom edge of the header, the column borders).
    grid: COLORREF,
    /// The highlight background of a selected list row (with focus). A light accent measured from
    /// Explorer (light) / an achromatic gray (dark); the text color stays [`Palette::text`] even
    /// when selected (#731).
    sel_bg: COLORREF,
    /// The text color of a selected row. In light/dark it equals [`Palette::text`] (= selecting
    /// does not change the color). It splits off to `COLOR_HIGHLIGHTTEXT` only in high contrast
    /// (#905).
    sel_text: COLORREF,
    /// The highlight background of a selected list row (without focus = an inactive pane).
    /// Achromatic gray.
    sel_bg_inactive: COLORREF,
    /// The background when hovering a selected row of an inactive pane (#675).
    sel_hover_bg_inactive: COLORREF,
    /// The 1px border that outlines a selected list row (with focus). An accent-derived color
    /// measured from Explorer.
    sel_stroke: COLORREF,
    /// The background of a hovered list row (#731).
    hover_bg: COLORREF,
    /// The background when hovering a selected list row (#675). One step darker than the selection.
    sel_hover_bg: COLORREF,
    /// The background of a selected/hovered tree row (with focus). A subtle gray following the
    /// WinUI NavigationView.
    tree_sel_bg: COLORREF,
    /// The background when hovering a selected tree row (#675).
    tree_sel_hover_bg: COLORREF,
    /// The background of a selected tree row (without focus). Lighter still.
    tree_sel_bg_inactive: COLORREF,
    /// The background when hovering a selected tree row of an inactive pane (#675).
    tree_sel_hover_bg_inactive: COLORREF,
    /// The 1px solid border of the keyboard focus row (the current row) (#731).
    focus_stroke: COLORREF,
    /// The accent color. Used for the selection indicator of the tree and the drop destination
    /// highlight.
    accent: COLORREF,
    /// The glyph and body color of the in-view placeholder (#897). It is the explanatory text shown
    /// when there are no rows, so it uses a secondary color one step weaker than the row text of
    /// real data.
    placeholder_text: COLORREF,
    /// The color of the 1px border that shows hover in high contrast (#905).
    hover_stroke: COLORREF,
    /// Whether this is the high-contrast color scheme (#905). When true, the rounded corners of the
    /// backplate are dropped, and the hover of an unselected row is not filled but shown with the
    /// border of [`Palette::hover_stroke`].
    high_contrast: bool,
    /// The marker color that fills the match range of the incremental search (#1469). Not used in
    /// high contrast, where an underline in the text color is drawn under the match range.
    search_match_fill: COLORREF,
    /// The match position marker of the incremental search (#2294). The color of the mark drawn in
    /// the band at the right end of the list. In high contrast the ground of the band is painted
    /// with `bg` first, and then this color (`COLOR_WINDOWTEXT`) is drawn.
    search_marker_fill: COLORREF,
}

impl Palette {
    /// Derives the list view colors from the color tokens.
    fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            bg: tokens.layer_fill_default,
            text: tokens.text_primary,
            header_bg: tokens.solid_background_base,
            header_text: tokens.text_primary,
            grid: tokens.divider_stroke_default,
            sel_bg: tokens.selection_fill,
            sel_text: tokens.selection_text,
            sel_bg_inactive: tokens.selection_fill_inactive,
            sel_hover_bg_inactive: tokens.selection_hover_fill_inactive,
            sel_stroke: tokens.selection_stroke,
            hover_bg: tokens.list_hover_fill,
            sel_hover_bg: tokens.selection_hover_fill,
            tree_sel_bg: tokens.tree_selection_fill,
            tree_sel_hover_bg: tokens.tree_selection_hover_fill,
            tree_sel_bg_inactive: tokens.tree_selection_fill_inactive,
            tree_sel_hover_bg_inactive: tokens.tree_selection_hover_fill_inactive,
            focus_stroke: tokens.focus_stroke,
            accent: tokens.accent_fill_default,
            placeholder_text: tokens.text_secondary,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
            search_match_fill: tokens.search_match_fill,
            search_marker_fill: tokens.search_marker_fill,
        }
    }
}

// ============================================================
// Window state (stored in GWLP_USERDATA as a Box)
// ============================================================

/// The drawing state held by the HWND of an `ItemListView`.
struct ViewState {
    /// The model to display. The view owns it, so it can hold it without worrying about lifetimes,
    /// and `WM_PAINT` calls `data(index)` only for the visible range without materializing every
    /// item (a virtual view).
    model: Option<Box<dyn ItemModel>>,
    /// Geometry computation (holds the item count, the viewport height and the scroll amount).
    layouter: Layouter,
    /// Selection, focus and check state.
    selection: SelectionManager,
    /// The **stable key** of the group when keyboard focus is on a group heading (#1292).
    ///
    /// A heading does not exist in the model's visible index space (#880: a heading is a row that
    /// only the `Layouter` knows), so `SelectionManager::current()` cannot express "focus on the
    /// heading". The focus row drops out of the visible index the moment the group is collapsed, so
    /// without this **← can collapse but → cannot restore**.
    ///
    /// **It is held by key, not by position.** By position, when switching to descending order (the
    /// order of the groups is reversed as a whole), a differential update or a background sort
    /// changes only the order while the number of groups stays the same, the focus would silently
    /// move to a different group at the same position. The read ([`group_focus::focused`]) looks up
    /// the current position from the key again, so it follows the same group even if the order
    /// changes, and becomes `None` if the group is gone.
    focus_group: Option<GroupKey>,
    /// A scaled copy of the layout constants (held because the view side also refers to the column
    /// definitions and the row height).
    metrics: LayoutMetrics,
    /// The header label of each column (in the same order and number as `metrics.columns`).
    headers: Vec<String>,
    /// The current client height (including the header, px). Used to compute the page of the
    /// scroll bar.
    viewport_height: i32,
    /// The current client width (px). Used in tree mode to make the name column follow the full
    /// width.
    client_width: i32,
    /// The current DPI.
    dpi: u32,
    /// The color scheme.
    palette: Palette,
    /// The color of the bands laid on every other row for alternating row colors (#1430). **`None`
    /// draws no bands** (the default, high contrast, anything other than the details display).
    ///
    /// It is not mixed into [`Palette`] because the palette is a pure derived view of the tokens,
    /// whereas this value includes **the user's settings** (`[theme] alternating_rows` and the
    /// color override). The value is decided in one place by
    /// [`Theme::alternating_row_fill`](crate::presentation::theme::Theme::alternating_row_fill),
    /// and both the view creation and `apply_theme` take it from there.
    alternating_fill: Option<COLORREF>,
    /// The dimming amount of an inactive pane (#1429). After the content is drawn, [`Palette::bg`]
    /// is laid over it at this opacity. **0 does not dim** (the default, high contrast, the active
    /// pane).
    ///
    /// The view cannot tell "whether it is active" (the presence of focus cannot substitute — when
    /// the application is deactivated both panes lose focus, and the tree uses the same view
    /// implementation). The value is pushed in by
    /// [`PaneManager`](crate::presentation::windows::window_state::PaneManager).
    inactive_dim: u8,
    /// The matcher this view uses to highlight the visible rows during an incremental search
    /// (#1469). `None` means no search is running, or that this tab is not a target (anything other
    /// than the active tab of the active pane). Only [`ItemListView::set_search_highlight`]
    /// rewrites it.
    search_highlight:
        Option<std::sync::Arc<crate::application::incremental_matcher::IncrementalMatcher>>,
    /// Whether a mark search is in progress (#2293 M2). When true, the fill of the matched part by
    /// [`search_highlight`](Self::search_highlight) is not done for unchecked rows. Only
    /// [`ItemListView::set_search_highlight`] rewrites it.
    search_highlight_marked_only: bool,
    /// The set of match indexes that the match markers at the scroll position (#2294) draw. Only
    /// [`scroll_markers::refresh`] in `WM_PAINT` rewrites it, and `paint_dirty` reads it.
    scroll_markers: scroll_markers::HitCache,
    /// The drawing font (owned and destroyed by this view).
    font: HFONT,
    /// The label layout values for one generation of the [`font`](Self::font) — the height of one
    /// line (real px, #1624) and the cache of the middle-ellipsis results (#1625). The label frame
    /// of the grid, the cell height and the `EDIT` height of the inline rename are derived from the
    /// line height.
    ///
    /// It holds no constant at 96 DPI because the line height changes with the type ramp (#670) and
    /// the font the user specifies (`Theme::font_family` / `font_size`), and cannot be derived by
    /// multiplying by the DPI. The routes that replace the font (creation, theme application, DPI
    /// change) have no choice but to call [`LabelLayout::for_font`] again, so a string that was
    /// fitted with the old font never remains (guaranteed by the type in [`label_layout`]).
    ///
    /// [`LabelLayout::for_font`]: label_layout::LabelLayout::for_font
    label: label_layout::LabelLayout,
    /// The system image list (a shared handle. It must not be destroyed).
    image_list: HIMAGELIST,
    /// An independent image list dedicated to custom icons (the SVGs of cloud roots and the like).
    /// [`ItemListView::add_custom_icon`] creates and owns it on first use, and at draw time only an
    /// iIcon at or above [`CUSTOM_ICON_BASE`] is looked up here (anything else goes to the system
    /// list). It is independent because with a duplicate (snapshot) of the system list, an icon
    /// index newly registered with the shell after the duplication would be out of range and draw
    /// blank (#656 review). Destroyed on `WM_DESTROY`.
    custom_image_list: Option<HIMAGELIST>,
    /// Cache of (SVG resource ID, fill color) → the registered custom iIcon. It keeps the image
    /// list from growing by rasterizing and appending the same SVG at every re-display (#656
    /// review). **The key is the pair of res_id and color.** With res_id alone, when a different
    /// color is baked, the second color would pull the cache of the first and a different tag would
    /// get the same picture (#1771).
    svg_icon_cache: HashMap<(u16, Option<u32>), i32>,
    /// The real icons resolved asynchronously (**stable ID (source index)** → iIcon + the shell's
    /// overlay index, #548 / #898). Right after enumeration the model's provisional icon is
    /// drawn, and the value resolved by [roles_updater](crate::application::roles_updater) is held
    /// here as an override. Even if the display index shifts in a differential update, the key is
    /// the stable ID, so it is not applied by mistake. Cleared by `set_model`.
    icon_overrides: HashMap<usize, IconRef>,
    /// The cell text resolved asynchronously (**(stable ID, column)** → display string, #1105). The
    /// text version of `icon_overrides`; it holds the values of columns that cannot be derived
    /// synchronously from `FileItem` (the "Status" column = a shell property). Before resolution,
    /// or when unresolved (a non-cloud item and the like), there is no entry and it is drawn as an
    /// empty cell. Even if the display index shifts in a differential update, the key is the stable
    /// ID, so it is not applied by mistake. Cleared by `set_model`.
    cell_overrides: HashMap<(usize, ColumnId), CellOverride>,
    /// The view-side LRU cache of asynchronously generated thumbnails (**stable ID** → owned
    /// `HBITMAP`) (#534 Phase 3). It pairs with `icon_overrides`. It is set aside on exceeding the
    /// capacity, on `set_model` and on destruction, and `DeleteObject` runs on the drop of
    /// `Box<dyn ThumbBitmap>`. The real drawing is #535.
    thumbnails: crate::presentation::itemviews::thumbnail_cache::ThumbnailCache,
    /// Whether scrolling is in progress (prevents `ILVN_SCROLL_BEGIN`/`END` from being sent twice).
    scrolling: bool,
    /// The display mode (List / Tree / Grid).
    mode: ViewMode,
    /// The icon size tier of the grid display (#883). It is kept in modes other than Grid too, so
    /// the original size returns when going down to details and coming back. The cell geometry
    /// ([`grid_metrics`] / [`build_grid_metrics`]) and the drawing (`renderer::draw_grid_cell`)
    /// refer to it.
    icon_size: IconSize,
    /// The new display tier confirmed by Ctrl+wheel (#883). It is placed before sending
    /// `ILVN_ICON_SIZE_CHANGED`, and the parent takes it with
    /// [`ItemListView::take_pending_icon_size`] to persist it and resubmit the thumbnails.
    pending_icon_size: Option<(ViewMode, IconSize)>,
    /// Whether the "Location" column of search results (#653) is being shown. It matters only in
    /// List mode. `set_model` switches it by looking at `ItemModel::has_location()`, and it is kept
    /// across `apply_theme` (DPI/theme reapplication) too.
    show_location: bool,
    /// The base set of the "columns to show (visible columns)" chosen by the user (#836). `None` is
    /// the default = show all 4 base columns (Name/Size/Type/Modified). `Some` is the set of
    /// columns to show, and it always includes Name, which is mandatory. The "Location" column of
    /// search results ([`show_location`](Self::show_location)) is on a separate axis independent of
    /// this set (it comes and goes automatically on search) and is not included here. To keep the
    /// column order stable in the canonical order (Name→Size→Type→Modified→Status),
    /// [`build_metrics`] scans in the canonical order and picks and chooses.
    visible_columns: Option<Vec<ColumnId>>,
    /// UI state specific to tree mode (expand requests, selection change notification, expansion
    /// change notification).
    tree: TreeUiState,
    /// The progress state of the internal/external D&D (#587/#588/#590) (both roles, drag source
    /// and drop destination). Defined in [`dnd::DndState`].
    dnd: dnd::DndState,
    /// The tracking state of the mouse gesture (#1436). `Some` only while the right button is held.
    /// Defined in [`gesture::Pending`]. A right press on a row goes to the
    /// [`dnd::DndState::rdrag`] side by default.
    gesture: Option<gesture::Pending>,
    /// The progress state of the rectangle (rubber band) selection by dragging from a blank area
    /// (#838). Defined in [`rubber_band::RubberBand`]. If the press position is a row it goes to
    /// D&D, if blank it goes here.
    rubber: rubber_band::RubberBand,
    /// The pending state of the sort request (#540). The request confirmed by a header click and
    /// the basis of the toggle decision.
    sort: SortRequest,
    /// The row that was middle-clicked (#1418). Set on `WM_MBUTTONUP`, and taken out by the parent
    /// that received `ILVN_MIDDLE_CLICK` (taking it out clears it).
    ///
    /// **The meaning of the value changes with the mode**: the node handle in tree mode, the
    /// display index in List/Grid. The take-out is split into
    /// [`ItemListView::take_pending_middle_click`] /
    /// [`ItemListView::take_pending_middle_click_node`], and both return `None` when the mode does
    /// not match, so even reading from the wrong side never leaks a number from a different space.
    pending_middle_click: Option<usize>,
    /// The tree node that was left-clicked with a modifier key, and its intent (#1468). Set when
    /// the click is confirmed on `WM_LBUTTONDOWN`, and taken out by the parent that received
    /// `ILVN_TREE_MODIFIER_CLICK` (taking it out clears it).
    ///
    /// The value is **always a node handle** (it is set only in tree mode). Unlike
    /// [`pending_middle_click`], its meaning does not change with the mode.
    ///
    /// [`pending_middle_click`]: Self::pending_middle_click
    pending_modifier_click: Option<(usize, ModifierClickAction)>,
    /// The selection state noted just before a row click with a modifier key, and the version of
    /// the order at that time ([`SelectionManager::structure_epoch`]) (#1737).
    ///
    /// `WM_LBUTTONDOWN` sets it only when `[navigation.double_click]` has an assignment for that
    /// modifier combination, and the following `WM_LBUTTONDBLCLK` takes it out (it is also dropped
    /// by the next press). The modifier click of the first strike rewrites even the checks (#600),
    /// so if it proceeds to a command, the selection is returned here before the target is aligned
    /// ([`ItemListController::on_modifier_dblclick_command`]). If the version of the order has
    /// changed, an index points at a different item, so it is not used.
    pre_modifier_click: Option<(SelectionSnapshot, u64)>,
    /// The backup of the selection during an instant filter (#642) session (in the stable ID
    /// space). So as not to lose a selection hidden by the filter, while filtering it holds "the
    /// whole selection as if there were no filter" by stable ID, and restores it to all items when
    /// the filter is released. `None` when the filter is off.
    filter_sel_backup: Option<FilterSelBackup>,
    /// The state of the hover row and the mouse tracking subscription (#731).
    hover: HoverState,
    /// The info tip (#896) that shows name/type/size/modified date when hover dwells. Used only in
    /// List/Grid mode (the tree is not a target). The window is created on first display.
    info_tip: InfoTip,
    /// The colors of the info tip. Updated on theme reapplication, like `palette`.
    tip_palette: TipPalette,
    /// The thumbnails of the info tip (#1435, keyed by stable ID). The requested size differs from
    /// that of the grid's `thumbnails`, so it is held separately, and the occasions for discarding
    /// (replacing the list, a DPI change, a difference in content/path) are the same.
    tip_thumbs: TipThumbCache,
    /// Of the info tips being shown now, the one that can wait for a thumbnail to arrive (#1435).
    /// If the arriving result is for this stable ID, the tip is shown again with the same content
    /// and the same anchor. `None` when the tip is folded away.
    tip_shown: Option<ShownTip>,
    /// The `(display index, stable ID)` of the thumbnail the parent is asked to generate (#1435).
    /// It is placed just before sending `ILVN_TIP_THUMBNAIL_WANTED`, and the parent takes it out
    /// with [`ItemListView::take_pending_tip_thumbnail`].
    pending_tip_thumb: Option<(usize, usize)>,
    /// The item whose generation was requested last (#1435). A result is accepted only when it
    /// matches this. It is dropped on replacing the list and on a difference of that item (so as
    /// not to attach a picture to a different item with the same stable ID, or to content from
    /// before the change).
    tip_requested: TipThumbRequest,
    /// The summary of the command target last notified to the parent (#677). The return value of
    /// [`command_target_summary`].
    last_command_target: CommandTargetSummary,
    /// The cache of the selection summary for the status bar, `(version of the check set at
    /// aggregation time, result)` (#680 / #2424).
    ///
    /// `ILVN_COMMAND_TARGET_CHANGED` fires even when only the focus moves, so as not to redo the
    /// recount of the mark count on a notification where the marks have not changed, it is held
    /// keyed by
    /// [`SelectionManager::check_epoch`](crate::presentation::itemviews::selection_manager::SelectionManager::check_epoch).
    /// Replacing the list, applying a differential update, filtering and sorting also involve
    /// writes to the check set, so the version advances and the cache is naturally invalidated when
    /// the content changes. It is not used when there are no marks (the fallback to the one cursor row)
    /// (see [`ItemListView::selection_summary`]).
    selection_summary_cache: Option<(u64, crate::presentation::utils::SelectionSummary)>,
    /// The progress state of column width overrides and column resizing (#834).
    columns: ColumnState,
    /// The in-view placeholder (#897). The controller sets it according to the start/completion/
    /// failure of enumeration, and only when there is not a single row does [`placeholder::draw`]
    /// draw it in the center. The zero-result case of a filter is derived not from here but from
    /// the model's `is_filtered()`.
    placeholder: ViewPlaceholder,
    /// The progress state of the inline rename (#899). Defined in [`inline_edit::InlineEdit`].
    inline: inline_edit::InlineEdit,
    /// The state at the time assistive technology was last notified (#802).
    /// [`accessible::pending_events`] compares it with the current value after every message and
    /// takes out only the difference (the sending side holds no state).
    last_a11y: accessible::Snapshot,
    /// The UIA fragment root (#1223). Created on first use by `WM_GETOBJECT` (`UiaRootObjectId`)
    /// and reused afterwards. At the start of `WM_DESTROY`, [`uia::on_destroy`] calls
    /// `UiaDisconnectProvider` and then removes it (to reliably cut off the tree handed to UIA, the
    /// same provider that was handed over is needed).
    uia_root: Option<windows::Win32::UI::Accessibility::IRawElementProviderSimple>,
}

/// The state of a column resize during a header border drag (#834). All in device px.
#[derive(Copy, Clone)]
struct ColResize {
    /// The column index being resized (the column whose right edge is being dragged).
    col_index: usize,
    /// The client x coordinate at the start of the drag (device px).
    start_x: i32,
    /// The width of the target column at the start of the drag (device px).
    orig_width: i32,
}

/// UI state specific to tree mode (#537). It gathers expand requests, selection change notification
/// and expansion change notification in one place. Unused in List/Grid mode (stays at the default).
#[derive(Default)]
struct TreeUiState {
    /// The handle of a node that was expanded and is waiting for its children to be fetched (from
    /// [`ItemModel::pending_load`]). The parent receives `ILVN_EXPAND_NEEDED` and takes it out with
    /// [`ItemListView::take_pending_expand`].
    pending_expand: Option<usize>,
    /// The selected node handle when `ILVN_TREE_SELECTION_CHANGED` was last sent to the parent.
    /// Used to detect the difference so as to notify only when the selected node changed by a user
    /// operation. Also updated by the programmatic [`ItemListView::select_node`], to prevent a
    /// duplicate notification right after.
    last_selected_node: Option<usize>,
    /// Whether the parent should be notified that the expanded/collapsed state changed by a user
    /// operation. Set by `on_tree_toggle`, and after the borrow is released
    /// `notify_tree_expansion_changed_if_pending` sends `ILVN_TREE_EXPANSION_CHANGED`. The
    /// receiving side makes the tree-watching watcher follow the expanded state again (stopping on
    /// collapse).
    pending_expansion_changed: bool,
}

/// The pending state of the sort request from a column header click (#540 Phase 2). [`SortSpec`]
/// (#1462).
#[derive(Default)]
struct SortRequest {
    /// The toggled sort request computed by a click on the header. Set on `WM_LBUTTONDOWN`, and
    /// after the `ILVN_HEADER_CLICK` notification the parent takes it with
    /// [`ItemListView::take_pending_sort`].
    pending: Option<SortSpec>,
    /// The sort the user requested last (#540 route B P2). A background sort does not update the
    /// model's sort state until it completes, so this value, not the model, is used as the basis of
    /// the toggle decision (so that ascending/descending switch correctly even on a re-click before
    /// the async completion). Reset by a new list (`set_model`) and returned to the default (Name
    /// ascending).
    requested: Option<SortSpec>,
}

/// The state of the hover row and the mouse tracking subscription (#731).
#[derive(Default)]
struct HoverState {
    /// The row being hovered (directly under the cursor), and the fade (#682) in and out of it.
    /// Updated on `WM_MOUSEMOVE` and cleared on `WM_MOUSELEAVE`. The hover background is drawn only
    /// on unselected rows.
    ///
    /// The current hover row is [`HoverFade::target`]. It also holds "which row is how dark right
    /// now", so a row on its way out (the row just after the cursor left) can be looked up here
    /// too.
    fade: HoverFade<usize>,
    /// The frame-stepping clock of the fade. It exists to advance by the real interval of
    /// `WM_TIMER`.
    clock: FadeClock,
    /// Whether `TrackMouseEvent(TME_LEAVE)` is already subscribed. Released on receiving
    /// `WM_MOUSELEAVE`.
    mouse_tracking: bool,
}

/// The state of column width overrides and column resizing (#834).
#[derive(Default)]
struct ColumnState {
    /// The user's overrides of column widths. Column → **logical px at 96 dpi**. If empty, every
    /// column uses the hard-coded default. On every route that rebuilds the columns (after
    /// `build_metrics_for`), `apply_width_overrides` converts by the DPI and applies them, so they
    /// are kept across mode switches and DPI changes. Updated by confirming a header drag and by
    /// applying saved values (`apply_saved_column_widths`).
    widths: HashMap<ColumnId, i32>,
    /// The progress state of a column resize by a header border drag. `WM_LBUTTONDOWN` starts it at
    /// the grip on the right edge of a column (`SetCapture`), `WM_MOUSEMOVE` follows the width,
    /// `WM_LBUTTONUP` confirms it and notifies the parent with `ILVN_COLUMN_RESIZED`.
    /// `WM_CAPTURECHANGED` aborts it (clears it).
    resize: Option<ColResize>,
    /// The logical width map of the List columns handed to the parent when a column resize is
    /// confirmed. Set on `WM_LBUTTONUP`, and the parent (`listview_notify_handler`) takes it with
    /// `take_pending_column_widths` on receiving `ILVN_COLUMN_RESIZED` and saves it to config.
    /// **Only [`stage_pending_widths`] sets it** (#1829).
    pending_widths: Option<std::collections::BTreeMap<String, i32>>,
    /// The content or the column configuration changed, so all columns need to be refit (the
    /// always-on autofit, #1829). [`autofit::mark_dirty`] sets it, [`autofit::arm_if_dirty`] in
    /// `WM_PAINT` arms the debounce timer, and [`autofit::run_pending`] actually fits and clears
    /// it.
    autofit_dirty: bool,
    /// Whether the debounce timer is already armed (#1829). It exists so that **it is re-armed only
    /// when a new mark arrives**; without it, it would be counted again at every `WM_PAINT` and
    /// would measure "quiet of painting" instead of "quiet of the content" (it would never elapse
    /// while hover repaints continue).
    autofit_armed: bool,
}

/// Puts the confirmed column widths (column config key → logical px at 96dpi) into the pending that
/// the parent takes (#834).
///
/// **The only exit by which column widths head to config.** Both the confirmation of a header drag
/// ([`finish_column_resize`]) and autofit ([`autofit`]) go through here (that they do is pinned by
/// the scan in `column_widths_reach_the_config_through_one_gate`).
///
/// While the always-on autofit is on (#1829) it **puts nothing**. If widths were saved while the
/// content decides them, as many "content widths as of the last time it was seen" as folders were
/// opened would accumulate in `ViewProperties.column_widths`, and a user who turned the setting
/// back off would be left with widths they do not recognize. Widths saved while it was off do not
/// pass through here and so stay intact, and come back as they were once it is turned off again.
fn stage_pending_widths(state: &mut ViewState, widths: std::collections::BTreeMap<String, i32>) {
    if widths.is_empty() || autofit::auto_fit_columns_enabled() {
        return;
    }
    state.columns.pending_widths = Some(widths);
}

/// A summary of the selection state that affects which command bar buttons are enabled (#677).
///
/// It holds not the selection set itself but only "whether there is a target" and "whether the
/// list is empty". `ILVN_COMMAND_TARGET_CHANGED` is sent only when this changes, so the comparison
/// is O(1) even for a selection of 100,000 items.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CommandTargetSummary {
    /// There is at least one checked item.
    has_checked: bool,
    /// There is a focus row.
    has_focus: bool,
    /// The list has items.
    has_items: bool,
    /// The focus row (the current selection cursor) itself. An identifying value so that the
    /// summary changes and `ILVN_COMMAND_TARGET_CHANGED` fires even when the focus moves from A to
    /// B (#795). This lets the preview follow the selection. It does not affect which commands are
    /// enabled (that is decided only by the 3 bools above).
    focus: Option<usize>,
    /// The count of the highlighted selection (#796). A count so that the summary changes and
    /// `ILVN_COMMAND_TARGET_CHANGED` fires even in the case where only the selection set grows or
    /// shrinks while neither the focus nor `has_checked` changes (for example, after Ctrl-selecting
    /// A and B, Ctrl-clicking the current B to release it: `{A,B}`→`{A}`). O(1) with
    /// `BTreeSet::len`.
    ///
    /// The purpose at introduction was to make the multi-selection digest of the preview follow,
    /// but both the digest and the status bar now go by marks (#2424 / #2430), so none of today's
    /// receivers (enabling, the status bar, the preview) depends on the highlight count. A change
    /// in marks is picked up by `check_epoch`, and a move of the cursor by `focus`.
    selected_count: usize,
    /// The version of the check set (#2424). The status bar's "N selected" counts the marks, so
    /// even in the case where marks grow or shrink while `has_checked` stays true and the focus
    /// does not move (mark invert, mark by pattern, the second toggle of mark all, and so on), the
    /// summary is changed to send the notification and make the display follow. The boolean
    /// `has_checked` or a count is not enough (with an invert the counts coincide by chance).
    ///
    /// **It is fixed to `None` when there is not a single mark.** `set_count` / `remap` / `reset`
    /// write to the check set and advance the version regardless of whether there are marks, so if
    /// it were carried as is, a notification would fly at every batch appended by streaming
    /// enumeration, every keystroke of an instant filter and every differential update applied by
    /// watching. With 0 marks, "N selected" is decided by the cursor row, which `focus` picks up.
    check_epoch: Option<u64>,
}

/// Derives the summary of the command target from the current selection state.
fn command_target_summary(state: &ViewState) -> CommandTargetSummary {
    CommandTargetSummary {
        has_checked: state.selection.has_any_checked(),
        has_focus: state.selection.current().is_some(),
        has_items: state.selection.count() > 0,
        focus: state.selection.current(),
        selected_count: state.selection.selected_count(),
        check_epoch: state
            .selection
            .has_any_checked()
            .then(|| state.selection.check_epoch()),
    }
}

/// A backup that holds the selection state during an instant filter by stable ID (#642).
#[derive(Default, Clone)]
struct FilterSelBackup {
    selected: Vec<usize>,
    checked: Vec<usize>,
    current: Option<usize>,
    anchor: Option<usize>,
}

impl ViewState {
    /// The displayable height of the row area (the part excluding the header, px). The page size of
    /// the scroll bar.
    fn rows_viewport_height(&self) -> i32 {
        (self.viewport_height - self.metrics.header_height).max(0)
    }
}

/// Builds the `ColumnSpec` (scaled width) of any single column from the column registry (#887). The
/// default width and right alignment have [`columns::column_def`] as their single source of truth.
/// An unknown ID is handled with the fallback default width.
fn base_column_spec(column: ColumnId, dpi: u32) -> ColumnSpec {
    ColumnSpec {
        column,
        width: columns::default_width(column) * dpi as i32 / 96,
        right_aligned: columns::right_aligned(column),
    }
}

/// Normalizes the visible column set into the canonical order, deduplicated, with Name mandatory
/// (#836). `None` (unset) returns the columns of the default display
/// ([`default_visible_columns`]). The scan source for `Some` is **all toggleable columns**
/// ([`base_columns`]), so the "Status" column (#1105), hidden by default, also passes if the user
/// chooses it. The location column (#653) is outside the user's visible column set and so is
/// excluded. The result always starts with `Name` and is in the canonical order.
fn normalize_visible_columns(visible: Option<&[ColumnId]>) -> Vec<ColumnId> {
    let Some(set) = visible else {
        return default_visible_columns();
    };
    // Scan in the canonical order (registry order) and pick only the base columns in the set. Name
    // is mandatory.
    base_columns()
        .into_iter()
        .filter(|c| *c == columns::NAME || set.contains(c))
        .collect()
}

/// Builds the details column definitions for the given DPI. `visible` is the visible set of base
/// columns the user chose (#836; `None` means all base columns). When `show_location` is true, the
/// "Location" column for search results (#653) is added at the end (a separate axis independent of
/// the visible set).
fn build_metrics(dpi: u32, show_location: bool, visible: Option<&[ColumnId]>) -> LayoutMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    let mut cols: Vec<ColumnSpec> = normalize_visible_columns(visible)
        .into_iter()
        .map(|c| base_column_spec(c, dpi))
        .collect();
    if show_location {
        // The location column (#653) is also built from the column registry's definition (width,
        // right alignment).
        cols.push(base_column_spec(columns::LOCATION, dpi));
    }
    LayoutMetrics {
        row_height: scale(ROW_HEIGHT),
        header_height: scale(HEADER_HEIGHT),
        indent_per_level: scale(INDENT_PER_LEVEL),
        columns: cols,
    }
}

/// Builds the column definitions of tree mode. No header (`header_height = 0`) and only one name
/// column. The width of the name column follows the client width, so an initial value is put in
/// and it is updated on `WM_SIZE`.
fn build_tree_metrics(dpi: u32) -> LayoutMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    LayoutMetrics {
        row_height: scale(ROW_HEIGHT),
        header_height: 0,
        indent_per_level: scale(INDENT_PER_LEVEL),
        columns: vec![base_column_spec(columns::NAME, dpi)],
    }
}

/// The `LayoutMetrics` of grid mode (#535). No header and no columns. The row height is made equal
/// to the cell height, so that nothing breaks even if a row-based fallback is used in computing the
/// scroll amount (the wheel and so on). The real cell geometry is handled by the [`GridMetrics`] of
/// the [`Layouter`]. The cell height changes with the icon size tier (#883).
fn build_grid_metrics(dpi: u32, icon_size: IconSize, label_line_height: i32) -> LayoutMetrics {
    LayoutMetrics {
        row_height: icon_size.cell_height_px(dpi, label_line_height),
        header_height: 0,
        indent_per_level: 0,
        columns: Vec::new(),
    }
}

/// The cell dimensions of grid mode (#535). Pixel values after scaling. They change with the icon
/// size tier (#883).
///
/// The group heading band (#1291) does **not follow** the icon size tier. A heading is one line of
/// text, so matching it to the cell height (over 200px at extra large) would fill the screen with
/// bands alone. Aligning it to the row height of the details display (`ROW_HEIGHT`) makes the look
/// of a heading the same regardless of the display mode.
fn grid_metrics(dpi: u32, icon_size: IconSize, label_line_height: i32) -> GridMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    GridMetrics {
        cell_width: scale(icon_size.cell_width()),
        cell_height: icon_size.cell_height_px(dpi, label_line_height),
        group_header_height: scale(ROW_HEIGHT),
    }
}

/// Builds the column definitions according to the mode. `show_location` is whether to show the
/// "Location" column (#653) of search results in List mode. `visible` is the visible set of base
/// columns the user chose in List mode (#836; `None` means all columns). Tree/Grid mode has no
/// columns, so both are ignored (no header).
fn build_metrics_for(
    mode: ViewMode,
    dpi: u32,
    show_location: bool,
    visible: Option<&[ColumnId]>,
    icon_size: IconSize,
    label_line_height: i32,
) -> LayoutMetrics {
    match mode {
        ViewMode::List => build_metrics(dpi, show_location, visible),
        ViewMode::Tree => build_tree_metrics(dpi),
        ViewMode::Grid => build_grid_metrics(dpi, icon_size, label_line_height),
    }
}

/// Applies the user's column width overrides (#834) to the newly built column definitions.
/// `overrides` are logical px at 96dpi, and are converted to the current DPI here. A column without
/// an override keeps the default width. It is called on every route that rebuilds the columns
/// (right after `build_metrics_for`), so that widths are kept across mode switches and DPI
/// changes.
fn apply_width_overrides(specs: &mut [ColumnSpec], overrides: &HashMap<ColumnId, i32>, dpi: u32) {
    if overrides.is_empty() {
        return;
    }
    for spec in specs.iter_mut() {
        if let Some(&logical) = overrides.get(&spec.column) {
            // The clamp is done **in device px** (#1911). The lower bound of the name column
            // includes a fixed part (checkbox + icon) that is not proportional to the DPI, so
            // clamping in logical px would be off by 1px at some DPIs.
            spec.width = (logical * dpi as i32 / 96).max(col_min_width(spec.column, dpi));
        }
    }
}

/// Synchronizes the model's visible index space (the item count and the group row structure) to the
/// `Layouter` and returns the count (#880).
///
/// **The count and the group row structure must always be put in together.** If only the count is
/// updated and the group row structure is forgotten, the rows shift by the heading rows, and it
/// surfaces as "the clicked row and the selected row are off by one". The routes that change the
/// count are scattered over more than 10 places, so instead of writing two lines at each entry
/// point, it is gathered here.
///
/// **What it reads is `state.model`, not an argument, so seat the model before calling it**
/// (#1978). If a route that replaces the model calls this first, the `Layouter` gets **the old
/// model's** count and group structure, and no route afterwards fixes it — none of `WM_SIZE`,
/// `update_scrollbar`, `ensure_visible` and `set_visible_columns` touches the count, so it stays
/// one generation old until whoever touches the model next synchronizes again (the rows drawn, the
/// scroll range and the hit test would all be based on the old count).
fn sync_model_layout(state: &mut ViewState) -> usize {
    let (count, groups) = match state.model.as_deref() {
        Some(model) => (model.count(), group_layout_of(model)),
        None => (0, None),
    };
    state.layouter.set_item_count(count);
    state.layouter.set_group_layout(groups);
    // The content changed = the always-on autofit (#1829) needs to refit. Every route that touches
    // the model goes through here, so there is no need to scatter the mark at each entry point.
    autofit::mark_dirty(state);
    count
}

/// Seats the rebuilt column definitions in the view (split out as a merge point in #1829).
///
/// Passing `Some` for `layouter` replaces the whole [`Layouter`] (routes that rebuild the count and
/// the viewport, such as a DPI change or a display mode switch). With `None` only the columns of
/// the current `Layouter` are replaced (routes where the geometry does not change, such as
/// switching visible columns or applying saved widths).
///
/// **Every route that rebuilds the columns goes through here.** Before, the 4 lines "build the
/// header labels → hand them to `layouter` → assign to `metrics`" were copied into 6 places, and
/// adding the following of the always-on autofit (#1829) would have required remembering all 6 —
/// a hole of the same shape as the gate following of `#1105`.
///
/// The automatic hiding of columns (#1422) is applied here too. Columns without enough width are
/// removed from `metrics.columns` before seating, so drawing, hit testing, autofit and the exposure
/// to assistive technology all deal only with the "visible columns". A route that received
/// `layouter` as `Some` has built the `Layouter` from the columns before narrowing, so the columns
/// are put in again before seating.
fn install_metrics(state: &mut ViewState, mut metrics: LayoutMetrics, layouter: Option<Layouter>) {
    if state.mode == ViewMode::List && auto_hide::auto_hide_columns_enabled() {
        metrics.columns = auto_hide::effective_columns(&metrics.columns, state.client_width);
    }
    match layouter {
        Some(mut layouter) => {
            layouter.set_columns(metrics.columns.clone());
            state.layouter = layouter;
        }
        None => state.layouter.set_columns(metrics.columns.clone()),
    }
    state.metrics = metrics;
    relabel_headers(state);
}

/// Re-decides the automatic hiding of columns (#1422) with the current client width and column
/// widths, and reseats the columns only when the visible columns change. Returns `true` if it
/// reseated.
///
/// Call it from routes where **only the width** changes without changing the column configuration —
/// a pane resize (`WM_SIZE`), autofit of all columns, switching the setting. A route that rebuilds
/// the columns is decided by [`install_metrics`], so it is not needed there. The widths of hidden
/// columns do not remain in `metrics`, so it is rebuilt from the visible set and the saved widths
/// (`state.columns.widths` holds the widths of all columns, the location column included) and
/// compared.
///
/// **It does not decide while a column is being dragged.** `ColumnState::resize` holds the grabbed
/// column by its order index, so if columns increase or decrease midway it would rewrite the width
/// of a different column. For the same reason it is not called from the confirmation of a drag
/// (`finish_column_resize`) or from the autofit of a single column either — if the very column that
/// was widened has a low priority, that column itself would disappear the moment the button is
/// released. It is decided at the next resize.
fn refresh_auto_hide(state: &mut ViewState) -> bool {
    if state.mode != ViewMode::List || state.columns.resize.is_some() {
        return false;
    }
    let mut metrics = build_metrics_for(
        state.mode,
        state.dpi,
        state.show_location,
        state.visible_columns.as_deref(),
        state.icon_size,
        state.label.line_height(),
    );
    apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
    let wanted: Vec<ColumnId> = if auto_hide::auto_hide_columns_enabled() {
        auto_hide::effective_columns(&metrics.columns, state.client_width)
            .iter()
            .map(|c| c.column)
            .collect()
    } else {
        metrics.columns.iter().map(|c| c.column).collect()
    };
    let current = state.metrics.columns.iter().map(|c| c.column);
    if current.eq(wanted.iter().copied()) {
        return false;
    }
    install_metrics(state, metrics, None);
    true
}

/// Rebuilds the header labels in the current locale (split out as a merge point in #1829).
///
/// **The only exit through which the header strings change.** The labels decide the lower bound of
/// the autofit width (`fitted_width`), so a locale switch
/// ([`ItemListView::update_column_headers`]) also needs the mark to refit.
fn relabel_headers(state: &mut ViewState) {
    state.headers = state
        .metrics
        .columns
        .iter()
        .map(|c| column_label(c.column))
        .collect();
    autofit::mark_dirty(state);
}

/// Maps the model's group boundaries to a [`GroupLayout`] (#880). `None` if not grouped.
fn group_layout_of(model: &dyn ItemModel) -> Option<GroupLayout> {
    let spans = model.group_spans();
    if spans.is_empty() {
        return None;
    }
    Some(GroupLayout::new(
        model.leading_ungrouped(),
        spans.iter().map(|s| s.visible_len()).collect(),
    ))
}

/// The string shown in a group heading ("label (count)", #880).
///
/// **Drawing ([`renderer`]) and the exposure to assistive technology ([`accessible`] / [`uia`],
/// #1292) go through the same function.** If only one of them changed the format, the heading seen
/// on screen and the name read aloud would disagree. The count shows the real count even while
/// collapsed (if it looked like 0 items as a result of collapsing, the group would be mistaken for
/// empty).
fn group_header_text(span: &GroupSpan) -> String {
    format!(
        "{} {}",
        // The heading is also a string derived from a name (#1987). A first-letter group falls into
        // the symbol bucket, so a control character never appears, but **the label of a type group
        // is the extension itself**, so a name like `a.tx\u{202E}t` reaches the heading as is.
        display_safe(&span.label),
        crate::fl!("group-header-count", count = span.total)
    )
}

/// In grid mode, reflects the grid geometry (mode, cell dimensions, viewport width) in the
/// [`Layouter`] (#535). In List/Tree mode it returns to the Detail geometry. Called on `WM_SIZE`,
/// DPI reapplication and mode switches.
fn sync_grid_layout(state: &mut ViewState) {
    if state.mode == ViewMode::Grid {
        state.layouter.set_mode(LayoutMode::Grid);
        state.layouter.set_grid_metrics(grid_metrics(
            state.dpi,
            state.icon_size,
            state.label.line_height(),
        ));
        state.layouter.set_viewport_width(state.client_width);
    } else {
        state.layouter.set_mode(LayoutMode::Detail);
    }
}

/// Applies the display mode (#535) and the grid icon size tier (#883), rebuilds the geometry and
/// repaints.
///
/// `None` for `mode` / `icon_size` keeps the current state. If both are the same as the current
/// state it is a complete no-op (scrolling and selection do not move). Tree mode (the left pane) is
/// outside the List/Grid switch, so nothing happens if the current or the specified mode is Tree.
///
/// The count, the viewport height, the selection, the checks and the resolved icons are kept. For
/// scrolling:
///
/// - **When the mode changes** it returns to the top. The geometry unit (row ⇔ cell row) differs
///   between modes, so keeping the px position is meaningless (behavior since #535).
/// - **When only the icon size changes** the item that was visible at the top is kept at the top.
///   Ctrl+wheel goes through here at every tier, so returning to the top would lose the place being
///   viewed at each enlargement.
///
/// The thumbnail LRU is discarded only **when one side of the frame changes** (= when the icon size
/// changes in the grid), and the discarded stable IDs are returned. If the bitmaps of the old size
/// stayed, they would be shown enlarged and blur until the generation of the new size arrives (the
/// acceptance criterion of #883). The caller returns these IDs to unresolved in the resolution
/// layer and resubmits them.
fn apply_display_geometry(
    hwnd: HWND,
    mode: Option<ViewMode>,
    icon_size: Option<IconSize>,
) -> Vec<usize> {
    // The geometry of the name cell changes, so if an edit is in progress, fold it away (#899).
    inline_edit::cancel(hwnd);
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return Vec::new();
    };
    let mode = mode.unwrap_or(state.mode);
    let icon_size = icon_size.unwrap_or(state.icon_size);
    // Tree is outside the List/Grid switch of the content pane.
    if state.mode == ViewMode::Tree || mode == ViewMode::Tree {
        return Vec::new();
    }
    let mode_changed = state.mode != mode;
    let size_changed = state.icon_size != icon_size;
    if !mode_changed && !size_changed {
        return Vec::new();
    }
    // The scroll anchor for when only the size changes (the item visible at the top). When the mode
    // changes it returns to the top, so it is not taken.
    let anchor = (!mode_changed).then(|| state.layouter.visible_range().0);
    // When the mode changes, drop the keyboard focus on a heading (#1292). A heading exists in both
    // the details display and the grid (#1291), but **the geometry is rebuilt entirely and
    // scrolling returns to the top**, so only a focus at a position that vanished from the screen
    // would remain. If it is not dropped here, the first key after the switch would collapse or
    // expand "a heading that is visible nowhere".
    if mode_changed {
        let _ = group_focus::clear(state);
    }
    state.mode = mode;
    state.icon_size = icon_size;
    // Release the old thumbnails only when one side of the frame changes in the grid. The details
    // display draws no thumbnails, so when only the tier is remembered while staying in details,
    // the cache is not touched (it is discarded the next time it comes to Grid).
    let dropped = if size_changed && mode == ViewMode::Grid {
        state.thumbnails.clear()
    } else {
        Vec::new()
    };

    // The "Location" column (#653) is List only. It is not shown in Grid.
    let want_location =
        mode == ViewMode::List && state.model.as_deref().is_some_and(|m| m.has_location());
    state.show_location = want_location;

    let count = state.model.as_deref().map_or(0, |m| m.count());
    let mut metrics = build_metrics_for(
        mode,
        state.dpi,
        want_location,
        state.visible_columns.as_deref(),
        icon_size,
        state.label.line_height(),
    );
    // Keep the saved column widths (#834) when returning to List (Grid has no columns, so it is a
    // no-op).
    apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
    let mut layouter = Layouter::new(metrics.clone());
    layouter.set_item_count(count);
    layouter.set_group_layout(state.model.as_deref().and_then(group_layout_of));
    layouter.set_viewport_height(state.viewport_height);

    install_metrics(state, metrics, Some(layouter));
    // For the grid, reflect the geometry (mode, cell dimensions, number of columns); for List,
    // return to Detail.
    sync_grid_layout(state);
    if let Some(anchor) = anchor {
        // `offset_to_reveal` is "the position where the whole item becomes visible with minimal
        // movement", so calling it after first scrolling to the end aligns the item to the top (if
        // there is no room below, it is clamped and stays at the end).
        let max = state.layouter.max_scroll_offset();
        state.layouter.set_scroll_offset(max);
        let offset = state.layouter.offset_to_reveal(anchor);
        state.layouter.set_scroll_offset(offset);
    }

    update_scrollbar(hwnd, state);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
    dropped
}

/// Moves the display tier by one tier with Ctrl+wheel (#883) and returns whether it moved.
///
/// The order of the tiers is [`Ladder`] (details → medium → large → extra large); rolling up
/// enlarges and rolling down shrinks. It clamps at both ends, so turning further at an end gives
/// `false` (the parent is not notified). The stable IDs of the discarded thumbnails cannot be
/// returned together with [`ViewState::pending_icon_size`] (the parent resubmits by itself on
/// receiving `WM_NOTIFY`), so they are dropped here and **the parent resubmits all of them by
/// re-seeding**.
fn shift_display_ladder(hwnd: HWND, wheel_delta: i32) -> bool {
    let steps = match wheel_delta.signum() {
        0 => return false,
        s => s,
    };
    let Some((mode, icon_size)) = (unsafe { state_mut(hwnd) }).map(|s| (s.mode, s.icon_size))
    else {
        return false;
    };
    // The tree (left pane) has no tiers.
    let Some(current) = Ladder::of(mode, icon_size) else {
        return false;
    };
    let next = current.shifted(steps);
    if next == current {
        return false;
    }
    let next_mode = next.view_mode();
    let next_size = next.icon_size(icon_size);
    let _ = apply_display_geometry(hwnd, Some(next_mode), Some(next_size));
    if let Some(state) = unsafe { state_mut(hwnd) } {
        state.pending_icon_size = Some((next_mode, next_size));
    }
    true
}

/// In tree mode, makes the only name column follow the client width (the row spreads to the full
/// width). When the client width is not yet settled, the scaled default width is used. It does
/// nothing in List mode.
fn sync_tree_column_width(state: &mut ViewState) {
    if state.mode != ViewMode::Tree {
        return;
    }
    let width = if state.client_width > 0 {
        state.client_width
    } else {
        columns::default_width(columns::NAME) * state.dpi as i32 / 96
    };
    if let Some(col) = state.metrics.columns.first_mut() {
        col.width = width;
    }
    state.layouter.set_columns(state.metrics.columns.clone());
}

/// The localized header label of a column. A thin wrapper that delegates to the column registry
/// (#887).
fn column_label(column: ColumnId) -> String {
    columns::column_label(column)
}

/// Folds "which column is in which order right now" into a single value (#1223).
///
/// The column elements exposed to assistive technology (header items, cells) point at themselves by
/// column number, so when the visible columns are switched (#836) or the "Location" column of
/// search results (#653) comes and goes, **the same number comes to point at a different column**.
/// The value is kept so that this change can be detected, and is used to invalidate the already
/// exposed elements and send a notification.
///
/// Instead of making the side that changed things advance a version, it is **derived from the
/// current state** (the same approach as comparing `structure_epoch` at every message). There are 7
/// routes that replace the column configuration, and an approach that makes each of them remember
/// would leak whenever one is added.
///
/// Columns are created only from the fixed table (the [`columns`] registry), so each column is
/// mapped to its index + 1 and packed 4 bits at a time. For the registry's column count (6), a
/// `u64` holds 16 columns.
fn column_signature(state: &ViewState) -> u64 {
    debug_assert!(
        columns::column_count() < 16,
        "column count does not fit in 4 bits"
    );
    state.metrics.columns.iter().fold(1u64, |acc, spec| {
        let tag = columns::column_index(spec.column).map_or(0, |i| i as u64 + 1);
        (acc << 4) | tag
    })
}

/// The name shown on screen (#1987). Only bidirectional control characters are expanded into the
/// `<U+202E>` spelling.
///
/// The exits that show a name in the list, the tree and the grid are gathered here. **Passing
/// `ItemRoles::name` as is is only for uses that do not draw** — the original of the inline rename
/// (`inline_edit`), the matching of the instant filter (`controller`) and the D&D decision (`dnd`)
/// do not work unless the name is the real one.
///
/// The autofit of column widths (`autofit`) also measures this through [`effective_cell_text`]. If
/// only one side were made harmless, the column width would be too small for the expanded spelling
/// and it would be eaten by `DT_END_ELLIPSIS`.
pub(super) fn display_name(roles: &crate::application::item_model::ItemRoles) -> Cow<'_, str> {
    display_safe(&roles.name)
}

/// Takes out the text to display in the given column from the row data. A thin wrapper that
/// delegates to the column registry (#887); only the name column goes through [`display_name`].
fn cell_text(column: ColumnId, roles: &crate::application::item_model::ItemRoles) -> Cow<'_, str> {
    if column == columns::NAME {
        return display_name(roles);
    }
    Cow::Borrowed(columns::cell_text(column, roles))
}

/// One cell override (#1105 / #39 / #1415). `text` is the display string.
///
/// `stale` is a mark that the value was restored from the persistent cache (#1415) and is not a
/// value re-measured on the spot. `apply_cached_cell_text` writes it as `true`, and
/// `apply_resolved_cell_text` (a value measured on the spot, the resolved result of the "Status"
/// column) always writes it as `false`. The drawing side ([`renderer`]) looks at `stale` and makes
/// the text color lighter — a cached value can go out of date, so it is given a look that can be
/// told apart from a measured value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CellOverride {
    pub text: String,
    pub stale: bool,
}

/// The text actually drawn in one cell (#1105 / #39). **If the side table has a value, it wins**;
/// otherwise it depends on the kind of column — a column whose value is filled by asynchronous
/// resolution ([`columns::resolved_role`] is `Some`) is an empty cell, and any other is looked up
/// from the row data [`ItemRoles`].
///
/// The side table is not dedicated to the "Status" column (#39) because there are **columns whose
/// value can be derived synchronously from the row data but should be overwritten later**. The
/// folder size computation replaces the ` <dir>` of the size column with the computed value. An
/// override is put in only when written on purpose, and it disappears on `set_model`
/// (re-enumeration) and on applying a differential update, so it never remains at odds with the row
/// data.
///
/// Before resolution, and for non-target items (non-cloud, virtual paths, `..`), there is no entry.
/// The same goes for views where `stable_id` cannot be looked up (the tree and the like). It pairs
/// with the icon's [`effective_icon`].
fn effective_cell_text<'a>(
    overrides: &'a HashMap<(usize, ColumnId), CellOverride>,
    stable_id: Option<usize>,
    column: ColumnId,
    roles: &'a crate::application::item_model::ItemRoles,
) -> Cow<'a, str> {
    if let Some(o) = stable_id.and_then(|k| overrides.get(&(k, column))) {
        return Cow::Borrowed(o.text.as_str());
    }
    if columns::resolved_role(column).is_some() {
        return Cow::Borrowed("");
    }
    cell_text(column, roles)
}

/// Whether this cell's override is "derived from the cache (stale)" (#1415). `false` if there is no
/// override (neither a measured value nor treated as out of date; there is simply none).
pub(super) fn is_cell_override_stale(
    overrides: &HashMap<(usize, ColumnId), CellOverride>,
    stable_id: Option<usize>,
    column: ColumnId,
) -> bool {
    stable_id
        .and_then(|k| overrides.get(&(k, column)))
        .is_some_and(|o| o.stale)
}

/// The iIcon of the icon actually drawn for row `index`. It uses the resolved override if there is
/// one, otherwise the model's provisional icon `placeholder`.
fn effective_icon(
    overrides: &HashMap<usize, IconRef>,
    index: usize,
    placeholder: IconRef,
) -> IconRef {
    overrides.get(&index).copied().unwrap_or(placeholder)
}

/// Finds the difference of the scroll offset (px) from the wheel rotation amount (a signed value
/// equivalent to `GET_WHEEL_DELTA_WPARAM`). A positive delta (rolling away from the user) is
/// upward = the offset decreases.
fn wheel_offset_delta(wheel_delta: i32, row_height: i32) -> i32 {
    // WHEEL_DELTA = 120. One notch moves WHEEL_ROWS_PER_NOTCH rows.
    -(wheel_delta * row_height * WHEEL_ROWS_PER_NOTCH / 120)
}

// ============================================================
// Public view
// ============================================================

/// An owner-draw child window that paints details through an `ItemModel`.
pub struct ItemListView {
    handle: HWND,
}

impl ItemListView {
    /// Creates a child window in details list mode. `id` is the child window ID (doubling as
    /// `HMENU`).
    pub fn new(parent: HWND, id: i32, theme: &Theme) -> Result<Self, windows::core::Error> {
        Self::new_with_mode(parent, id, theme, ViewMode::List)
    }

    /// Creates a child window in tree mode (no header, one name column, expand toggle).
    pub fn new_tree(parent: HWND, id: i32, theme: &Theme) -> Result<Self, windows::core::Error> {
        Self::new_with_mode(parent, id, theme, ViewMode::Tree)
    }

    /// Creates a child window with the given display mode.
    pub fn new_with_mode(
        parent: HWND,
        id: i32,
        theme: &Theme,
        mode: ViewMode,
    ) -> Result<Self, windows::core::Error> {
        ensure_class_registered();

        let dpi = current_dpi(parent);
        let is_dark = theme.get_current_mode() == ThemeMode::Dark;
        // At creation it is an ordinary list (no location column, default visible columns = all
        // columns). Search result display is switched by set_model through has_location, and the
        // visible columns are restored by seed_roles_updater_for_pane (#836). The icon size is
        // created at the default (medium), and the restoration of the saved value is done by
        // seed_roles_updater_for_pane (#883). The cell height of the grid is derived from the line
        // height of the font (#1624), so the font is created first and measured.
        let font = create_font(theme, dpi)?;
        let label = label_layout::LabelLayout::for_font(font);
        let metrics = build_metrics_for(
            mode,
            dpi,
            false,
            None,
            IconSize::default(),
            label.line_height(),
        );
        let headers = metrics
            .columns
            .iter()
            .map(|c| column_label(c.column))
            .collect();

        let state = Box::new(ViewState {
            model: None,
            layouter: Layouter::new(metrics.clone()),
            selection: SelectionManager::new(),
            focus_group: None,
            metrics,
            headers,
            viewport_height: 0,
            client_width: 0,
            dpi,
            palette: Palette::from_tokens(theme.colors()),
            alternating_fill: theme.alternating_row_fill(),
            inactive_dim: 0,
            search_highlight: None,
            search_highlight_marked_only: false,
            scroll_markers: scroll_markers::HitCache::default(),
            font,
            label,
            image_list: icon_helper::get_system_image_list(true),
            custom_image_list: None,
            svg_icon_cache: HashMap::new(),
            icon_overrides: HashMap::new(),
            cell_overrides: HashMap::new(),
            thumbnails: crate::presentation::itemviews::thumbnail_cache::ThumbnailCache::default(),
            scrolling: false,
            mode,
            icon_size: IconSize::default(),
            pending_icon_size: None,
            show_location: false,
            visible_columns: None,
            tree: TreeUiState::default(),
            dnd: dnd::DndState::default(),
            gesture: None,
            rubber: rubber_band::RubberBand::default(),
            sort: SortRequest::default(),
            pending_middle_click: None,
            pending_modifier_click: None,
            pre_modifier_click: None,
            filter_sel_backup: None,
            hover: HoverState::default(),
            info_tip: InfoTip::default(),
            tip_palette: TipPalette::from_tokens(theme.colors()),
            tip_thumbs: TipThumbCache::default(),
            tip_shown: None,
            pending_tip_thumb: None,
            tip_requested: TipThumbRequest::default(),
            last_command_target: CommandTargetSummary::default(),
            selection_summary_cache: None,
            columns: ColumnState::default(),
            placeholder: ViewPlaceholder::default(),
            inline: inline_edit::InlineEdit::default(),
            last_a11y: accessible::Snapshot::default(),
            uia_root: None,
        });

        // WS_BORDER draws a border around the list (the same as the native ListView; so that the
        // pane border in the 2-pane layout does not blend into the background). WS_CLIPCHILDREN is
        // to protect the EDIT of the inline rename (#899). Without it, the self-painted `BitBlt`
        // paints over the child and the EDIT looks gone until it is redrawn.
        let style = WS_CHILD.0
            | WS_VISIBLE.0
            | WS_VSCROLL.0
            | WS_CLIPSIBLINGS.0
            | WS_CLIPCHILDREN.0
            | WS_BORDER.0;
        let handle = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                WINDOW_STYLE(style),
                0,
                0,
                800,
                600,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                Some(Box::into_raw(state) as *const _),
            )?
        };

        // Make the standard scroll bar of the non-client area follow the theme.
        apply_window_dark_mode(handle, is_dark);

        // The name for assistive technology (#802). This class does not draw its window text, so it
        // can be made to be called "File list" and "Folder tree" without changing the look.
        accessible::apply_accessible_name(handle, mode);

        // Register an IDropTarget to accept drops from outside (Explorer and the like) into
        // NextFiler (#588). RegisterDragDrop holds the COM object with AddRef, so the local
        // `target` may be dropped (it is released by RevokeDragDrop in WM_DESTROY). It assumes
        // creation on a UI thread where OleInitialize has been done.
        unsafe {
            let target: windows::Win32::System::Ole::IDropTarget =
                super::external_drop_target::ExternalDropTarget::new(handle).into();
            if let Err(e) = windows::Win32::System::Ole::RegisterDragDrop(handle, &target) {
                log::warn!("RegisterDragDrop failed: {:?}", e);
            }
        }

        Ok(Self { handle })
    }

    /// The child window handle.
    pub fn get_handle(&self) -> HWND {
        self.handle
    }

    /// Replaces the model to display. The view owns the model, and at draw time calls `data()` only
    /// for the visible rows.
    ///
    /// As the display of a new list, the scroll position returns to the top.
    pub fn set_model(&self, model: Box<dyn ItemModel>) {
        // When the list is swapped, the display index being edited points at a different item.
        // Discard the edit (#899).
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        // The model is the single source of the "Location" column of search results (#653). In List
        // mode, if the model's has_location and the current column configuration disagree, the
        // column definitions are rebuilt (scroll/count are kept by set_columns).
        let want_location = state.mode == ViewMode::List && model.has_location();
        if want_location != state.show_location {
            state.show_location = want_location;
            let mut metrics = build_metrics_for(
                state.mode,
                state.dpi,
                want_location,
                state.visible_columns.as_deref(),
                state.icon_size,
                state.label.line_height(),
            );
            apply_width_overrides(&mut metrics.columns, &state.columns.widths, state.dpi);
            install_metrics(state, metrics, None);
        }
        let count = model.count();
        // **Seat the model before synchronizing** (#1978). `sync_model_layout` reads `state.model`,
        // not an argument, so in the reverse order the `Layouter` would get the old model's count
        // and group structure, and no other route inside `set_model` puts the count in again. In
        // measurement, right after swapping a 100-item list for 3 items, the scroll range and hit
        // test for 100 rows remained, and in the opposite direction (3 items → 50 items) only 3 of
        // the 50 rows were drawn.
        state.model = Some(model);
        sync_model_layout(state);
        state.layouter.set_scroll_offset(0);
        // The real icons resolved for the old list are invalid for the new list, so discard them.
        state.icon_overrides.clear();
        // The asynchronously resolved cell text ("Status" column, #1105) also belongs to the old
        // list, so discard it. If kept, reuse of a stable ID would show an old status on an
        // unrelated row at the destination (the same kind of failure as #1121).
        state.cell_overrides.clear();
        // The thumbnails of the old list are invalid too. Setting them aside releases the HBITMAPs
        // (#534). The tip's (#1435) are in the same stable ID space, so if kept, a picture of the
        // old list would appear on an unrelated item at the destination.
        state.thumbnails.clear();
        state.tip_thumbs.clear();
        state.tip_requested.forget();
        state.tree.last_selected_node = None;
        // A new list has the model default (Name ascending). The toggle basis is reset too (#540
        // route B P2).
        state.sort.requested = None;
        // With a new list, the selection backup of the instant filter is also discarded (#642).
        state.filter_sel_backup = None;
        // The hover row of the old list is invalid (it follows again on the next WM_MOUSEMOVE). The
        // info tip (#896) also points at an item of the old list, so fold it away. Hover is keyed
        // by index, so the fade (#682) is also stopped midway and discarded — if kept, a
        // **different item** of the new list would fade out while glowing faintly.
        state.hover.fade.clear();
        stop_hover_fade(self.handle, state);
        cancel_info_tip(self.handle, state);
        // The list was swapped = the destination of the spring-loaded navigation (#902) has
        // arrived. Only here is it armed again (the navigation is asynchronous, so this is a guard
        // against firing repeatedly over the old list). It is fine to reset it on a `set_model`
        // that came by a route other than spring — `spring_disarmed` is set only right after the
        // spring fired, and if the list was swapped since then, it is nothing other than a
        // situation where arming again is allowed.
        state.dnd.spring_disarmed = false;
        state.selection.reset();
        // Also drop the keyboard focus (#1292) still pointing at a group heading of the old list.
        // When swapped for a list with the same count, the range check of `focused` alone could
        // leave the old value.
        state.focus_group = None;
        state.selection.set_count(count);
        // As in the current ListView, List mode creates the selection/focus on the first row when
        // the list is reflected (the equivalent of pane_controller's
        // set_selected_item(index_to_select)). Tree mode creates no default selection. The tree's
        // selection is given by sync_tree_with_current_path selecting "the node of the current
        // path". If the first root (the user folder and the like) were selected by default, the
        // selection would appear to remain on that unrelated node at a structural change such as
        // cloud expansion (#503 point 10 from the in-app verification).
        if count > 0 && state.mode != ViewMode::Tree {
            state.selection.select_single(0);
        }
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// **Appends a batch of the streaming enumeration to the end in arrival order** (#533).
    ///
    /// For the incremental display of huge directories. Unlike `set_model`, it keeps the scroll
    /// position and the selection, and only increases the count and repaints. It does not sort (the
    /// model is rebuilt entirely when enumeration completes). It does nothing if the model is not a
    /// flat model.
    pub fn append_streaming_batch(&self, items: Vec<FileItem>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let count = {
            let Some(flat) = state.model.as_deref_mut().and_then(|m| m.as_flat_mut()) else {
                return;
            };
            flat.append_items(items);
            flat.count()
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Starts the inline rename (#899) on the row at display order `index`. Returns `true` if it
    /// could start. It returns `false` for out of range and `..`, and the caller falls back to a
    /// dialog. `initial` is the initial text used in place of the row's display name (#2414).
    pub fn begin_inline_rename(&self, index: usize, initial: Option<&str>) -> bool {
        // The caller passed the real name = a list that is edited by the real name (a Shell list,
        // #2414). The parent does not start editing a root row (one with no path tail)
        // (`start_inline_rename_at`), so it does not come here.
        inline_edit::begin(self.handle, index, initial, initial.is_some())
    }

    /// Starts the inline rename (#1050) on the row of node handle `node`. Returns `true` if it
    /// could start. `false` for a node that is collapsed and not visible, and outside tree mode.
    pub fn begin_inline_rename_node(&self, node: usize) -> bool {
        let Some(index) = ({
            let Some(state) = (unsafe { state_mut(self.handle) }) else {
                return false;
            };
            if state.mode != ViewMode::Tree {
                return false;
            }
            state
                .model
                .as_deref()
                .and_then(|m| m.as_tree())
                .and_then(|t| t.visible_index_of(node))
        }) else {
            return false;
        };
        inline_edit::begin(self.handle, index, None, false)
    }

    /// Takes out the `(display index, new name)` for which the inline rename was confirmed (taking
    /// it out clears it). A confirmation in the tree is not returned as a display index (use
    /// [`Self::take_pending_rename_node`]).
    pub fn take_pending_rename(&self) -> Option<(usize, String)> {
        let state = unsafe { state_mut(self.handle) }?;
        inline_edit::take_pending(state)
    }

    /// Takes out the **display index** of the neighboring row to continue editing with `Tab` /
    /// `Shift+Tab` (taking it out clears it, #1453). It is taken together with the confirmed
    /// content on receiving `ILVN_RENAME_COMMIT`, and the caller resolves it on the spot to a name
    /// and a real path.
    pub fn take_pending_advance(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        inline_edit::take_pending_advance(state)
    }

    /// Takes out the display index of the destination of the spring-loaded navigation (#902)
    /// (taking it out clears it). Called on receiving `ILVN_SPRING_NAVIGATE`.
    pub fn take_pending_spring(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        dnd::take_pending_spring(state)
    }

    /// Takes out the **display index** of the row that was middle-clicked (taking it out clears it,
    /// #1418). Called on the List/Grid view on receiving `ILVN_MIDDLE_CLICK`. Always `None` in tree
    /// mode (what the tree holds is a node handle, and reading it as a display index would give
    /// something else).
    pub fn take_pending_middle_click(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode == ViewMode::Tree {
            return None;
        }
        state.pending_middle_click.take()
    }

    /// Takes out the `(display index, stable ID)` of the thumbnail to be generated for the info tip
    /// (taking it out clears it, #1435). Called on receiving `ILVN_TIP_THUMBNAIL_WANTED`.
    pub fn take_pending_tip_thumbnail(&self) -> Option<(usize, usize)> {
        let state = unsafe { state_mut(self.handle) }?;
        state.pending_tip_thumb.take()
    }

    /// Receives the result of the thumbnail generation for the info tip (#1435). If `thumb` is
    /// `None`, it is remembered as "could not be made" and is not requested again for the same
    /// item. If it is not the item requested last (the list was swapped after the request, or that
    /// item changed), it is discarded.
    ///
    /// If the tip of that item is showing now, it is shown again with the picture at the same
    /// anchor (the tip becomes larger, so the position is measured again). One that arrives after
    /// the tip was folded away is only put into the cache, and the next time the pointer rests
    /// there the tip comes out with the picture from the start.
    pub fn apply_tip_thumbnail(
        &self,
        source_id: usize,
        thumb: Option<Box<dyn crate::application::roles_updater::ThumbBitmap>>,
    ) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            // After the view is destroyed: thumb is dropped here and the HBITMAP is released.
            return;
        };
        if !state.tip_requested.accept(source_id) {
            return;
        }
        state.tip_thumbs.insert(source_id, thumb);
        let Some(shown) = state
            .tip_shown
            .as_ref()
            .filter(|s| s.source_id == source_id)
        else {
            return;
        };
        let (content, anchor) = (shown.content.clone(), shown.anchor);
        let Some(Some(image)) = state.tip_thumbs.get(source_id) else {
            return;
        };
        let owner = unsafe { GetAncestor(self.handle, GA_ROOT) };
        let (palette, dpi) = (state.tip_palette, state.dpi);
        state
            .info_tip
            .show(owner, &content, Some(image), palette, dpi, anchor);
        // The auto-dismiss is counted again from the re-show. If the result arrives just before the
        // dismiss, the tip with the picture would vanish in an instant.
        unsafe {
            SetTimer(
                Some(self.handle),
                INFOTIP_AUTOPOP_TIMER_ID,
                INFOTIP_AUTOPOP_MS,
                None,
            );
        }
    }

    /// Takes out the handle of the tree node that was middle-clicked (taking it out clears it,
    /// #1418). Called on the tree view on receiving `ILVN_MIDDLE_CLICK`. Always `None` in List/Grid.
    pub fn take_pending_middle_click_node(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode != ViewMode::Tree {
            return None;
        }
        state.pending_middle_click.take()
    }

    /// Takes out the tree node that was left-clicked with a modifier key, and its intent (taking it
    /// out clears it, #1468). Called on receiving `ILVN_TREE_MODIFIER_CLICK`. Always `None` outside
    /// the tree.
    pub fn take_pending_modifier_click_node(&self) -> Option<(usize, ModifierClickAction)> {
        let state = unsafe { state_mut(self.handle) }?;
        if state.mode != ViewMode::Tree {
            return None;
        }
        state.pending_modifier_click.take()
    }

    /// Takes out the `(node handle, new name)` for which the inline rename of the tree was
    /// confirmed (taking it out clears it, #1050).
    pub fn take_pending_rename_node(&self) -> Option<(usize, String)> {
        let state = unsafe { state_mut(self.handle) }?;
        inline_edit::take_pending_node(state)
    }

    /// Reapplies the theme (DPI, dark/light, font, language).
    pub fn apply_theme(&self, theme: &Theme) {
        // The EDIT being edited holds the current font and colors. Fold it away before rebuilding
        // (#899).
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let dpi = current_dpi(self.handle);
        let is_dark = theme.get_current_mode() == ThemeMode::Dark;

        // Replace the font before the geometry (#1624). The cell height and label frame of the grid
        // are derived from the line height, so building metrics with the old font's line height
        // would be one generation off from the new font. Rebuilding `LabelLayout` also empties the
        // middle-ellipsis cache (#1625) at the same time — drawing a string fitted with the old
        // font using the new font would let `DT_END_ELLIPSIS` eat the extension. When creating the
        // font fails, nothing is replaced, so the cache is also correct as it is.
        if let Ok(font) = create_font(theme, dpi) {
            let old = std::mem::replace(&mut state.font, font);
            unsafe {
                let _ = DeleteObject(old.into());
            }
            state.label = label_layout::LabelLayout::for_font(state.font);
        }

        // Rebuild the layout at the new DPI while keeping the count, the scroll amount and the
        // viewport height. Whether the "Location" column (#653) of search results is present stays
        // as currently displayed.
        let count = state.model.as_ref().map_or(0, |m| m.count());
        let mut metrics = build_metrics_for(
            state.mode,
            dpi,
            state.show_location,
            state.visible_columns.as_deref(),
            state.icon_size,
            state.label.line_height(),
        );
        // The column width overrides (#834) are logical px at 96dpi. Convert them again at the new
        // DPI and keep them.
        apply_width_overrides(&mut metrics.columns, &state.columns.widths, dpi);
        let mut layouter = Layouter::new(metrics.clone());
        layouter.set_item_count(count);
        layouter.set_group_layout(state.model.as_deref().and_then(group_layout_of));
        layouter.set_viewport_height(state.viewport_height);
        layouter.set_scroll_offset(state.layouter.scroll_offset());

        install_metrics(state, metrics, Some(layouter));
        // When the DPI changes, thumbnails generated in real pixels of the old DPI no longer fit
        // the new frame (#883). They are discarded to avoid the old bitmaps being shown enlarged
        // while only the frame gets larger. Handled the same as when the size tier changes; the
        // resubmission in the new real pixels is done by the caller (`LayoutController::
        // apply_theme_all`), which looks at `dpi_changed` and re-seeds.
        if state.dpi != dpi {
            let _ = state.thumbnails.clear();
            // The requested size of the tip (#1435) is also DPI-scaled, so have it rebuilt in the
            // same way. A result for the old DPI that is still being generated is not accepted
            // either (if accepted it would go back into the cache, and since it is not enlarged it
            // would keep being shown small).
            state.tip_thumbs.clear();
            state.tip_requested.forget();
        }
        state.dpi = dpi;
        state.palette = Palette::from_tokens(theme.colors());
        // The alternating row color (#1430) is also taken again in this same one place. Both a
        // settings change (the whole `Theme` is rebuilt) and a high contrast switch
        // (`refresh_colors` rereads `high_contrast`) go through `apply_theme`, so no stale state
        // remains on only one side.
        state.alternating_fill = theme.alternating_row_fill();
        // The tip being shown stays with the old colors and old DPI, so fold it away (it is rebuilt
        // on the next hover).
        state.tip_palette = TipPalette::from_tokens(theme.colors());
        cancel_info_tip(self.handle, state);
        // Tree mode makes the name column follow the client width (the column width changes with a
        // DPI change).
        sync_tree_column_width(state);
        // Grid mode rebuilds the cell dimensions and the number of columns at the new DPI/width
        // (#535).
        sync_grid_layout(state);

        apply_window_dark_mode(self.handle, is_dark);
        update_scrollbar(self.handle, state);
        self.invalidate();
    }

    /// Sets the dimming amount of an inactive pane (#1429). `alpha` is the opacity of the
    /// background-color veil laid over the content, and 0 does not dim. It repaints only when the
    /// value changes (the distributing side calls it even when no state moved, so invalidating
    /// every time would run a full repaint of both panes at every navigation).
    pub fn set_inactive_dim(&self, alpha: u8) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if state.inactive_dim == alpha {
            return;
        }
        state.inactive_dim = alpha;
        self.invalidate();
    }

    /// Sets the matcher used to highlight the match range of the incremental search (#1469). `None`
    /// does not highlight. `marked_only` is whether a mark search is in progress (#2293 M2), and
    /// when true the matched part of unchecked rows is not painted. If the matcher is the same as
    /// before (`Arc::ptr_eq`, `None` with `None` included) and `marked_only` is also equal, it is a
    /// no-op — the distributing side ([`SearchController::sync_highlight`]) calls every view each
    /// time even when no state moved, so unless it is rejected here, every view would be
    /// invalidated at every full repaint during a search.
    ///
    /// [`SearchController::sync_highlight`]: crate::presentation::windows::window_state::SearchController::sync_highlight
    pub fn set_search_highlight(
        &self,
        matcher: Option<
            std::sync::Arc<crate::application::incremental_matcher::IncrementalMatcher>,
        >,
        marked_only: bool,
    ) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let matcher_unchanged = match (&state.search_highlight, &matcher) {
            (None, None) => true,
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
            _ => false,
        };
        if matcher_unchanged && state.search_highlight_marked_only == marked_only {
            return;
        }
        state.search_highlight = matcher;
        state.search_highlight_marked_only = marked_only;
        self.invalidate();
    }

    /// The current display mode (#535). `None` if the view is not initialized.
    pub fn view_mode(&self) -> Option<ViewMode> {
        unsafe { state_mut(self.handle) }.map(|s| s.mode)
    }

    /// Sets the name for assistive technology (#802) again in the current locale (#1667).
    ///
    /// It goes through the same [`accessible::apply_accessible_name`] as at creation
    /// (`ItemListView::new`). The name changes with the display mode (list or folder tree), so **it
    /// is looked up again from the mode at that time** — remembering and using the mode at creation
    /// would set a stale name after switching among List ⇄ Grid ⇄ Tree.
    pub fn apply_accessible_name(&self) {
        if let Some(mode) = self.view_mode() {
            accessible::apply_accessible_name(self.handle, mode);
        }
    }

    /// Switches the display mode of the content pane between List ⇄ Grid (#535).
    ///
    /// Tree mode (the left pane) is a different kind of view and is out of scope (ignored even if
    /// called). The count, the viewport height, the selection, the checks and the resolved
    /// icons/thumbnails are kept, and scrolling returns to the top (the geometry unit differs
    /// between modes, so keeping the px position is meaningless). The column definitions and cell
    /// dimensions are rebuilt and the view repaints. Turning the generation gate
    /// (`thumbnails_enabled`) ON/OFF and resubmitting are done by the caller (PaneController).
    pub fn set_view_mode(&self, mode: ViewMode) {
        let _ = apply_display_geometry(self.handle, Some(mode), None);
    }

    /// The current grid icon size tier (#883). `None` if the view is not initialized. It returns
    /// the held value even outside Grid mode (during the details display it also has a meaning as
    /// "the size for the next time it is made a grid").
    pub fn icon_size(&self) -> Option<IconSize> {
        unsafe { state_mut(self.handle) }.map(|s| s.icon_size)
    }

    /// The DPI this view currently uses for layout. `None` if the view is not initialized. Used by
    /// callers that convert a setting value in logical px (such as the icon size tier) to real
    /// pixels (#883).
    pub fn dpi(&self) -> Option<u32> {
        unsafe { state_mut(self.handle) }.map(|s| s.dpi)
    }

    /// Sets the icon size tier of the grid (#883). A no-op for the same tier.
    ///
    /// Rebuilds the cell geometry and repaints. **The thumbnail LRU cache is discarded** (when one
    /// side of the frame changes, the cached bitmaps no longer match the requested size, and
    /// enlarging them would blur). The discarded stable IDs are returned as the return value, so
    /// the caller returns them to unresolved in the resolution layer and resubmits them at the new
    /// size.
    #[must_use = "the discarded stable IDs must be returned to unresolved in roles_updater"]
    pub fn set_icon_size(&self, size: IconSize) -> Vec<usize> {
        apply_display_geometry(self.handle, None, Some(size))
    }

    /// Takes out the new display tier (display mode + icon size) confirmed by Ctrl+wheel (#883). It
    /// returns to `None` once taken. The parent (`listview_notify_handler`) calls it on receiving
    /// `ILVN_ICON_SIZE_CHANGED`, saves it to config and resubmits the thumbnails.
    pub fn take_pending_icon_size(&self) -> Option<(ViewMode, IconSize)> {
        unsafe { state_mut(self.handle) }.and_then(|s| s.pending_icon_size.take())
    }

    /// Switches between shown and hidden.
    pub fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.handle, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    /// Requests a repaint.
    pub fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// The half-open interval of display order indexes currently visible by scrolling.
    ///
    /// Obtaining the visible range for an owner-draw view, the counterpart of the native ListView's
    /// `LVM_GETTOPINDEX` + `LVM_GETCOUNTPERPAGE`. On receiving a scroll/resize notification, the
    /// parent reads this and passes it to the `update_viewport` of
    /// [roles_updater](crate::application::roles_updater).
    pub fn viewport_range(&self) -> ViewportRange {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return ViewportRange::default();
        };
        let (start, end) = state.layouter.visible_range();
        ViewportRange { start, end }
    }

    /// Takes out the handle of a node that was expanded in tree mode and is waiting for its
    /// children to be fetched (taking it out clears it).
    ///
    /// The parent calls this on receiving the `ILVN_EXPAND_NEEDED` notification, gets the source
    /// path with [`Self::node_load_path`], enumerates the children and returns them with
    /// [`Self::set_children`] (lazy populate).
    pub fn take_pending_expand(&self) -> Option<usize> {
        let state = unsafe { state_mut(self.handle) }?;
        state.tree.pending_expand.take()
    }

    /// The path used to fetch the children of node handle `node`. Pass the value that
    /// [`Self::take_pending_expand`] returned.
    pub fn node_load_path(&self, node: usize) -> Option<PathBuf> {
        let state = unsafe { state_mut(self.handle) }?;
        state.model.as_deref().and_then(|m| m.node_load_path(node))
    }

    /// Attaches the lazily fetched children `children` to node `node` and updates the tree.
    ///
    /// Returns the list of handles (in display order) of the attached child nodes. The driving side
    /// (`tree_controller`) registers the node→VirtualPath mapping with the returned handles and
    /// submits the role resolution jobs. It updates the layouter, the selection and the scroll bar
    /// to match the change in count, and repaints.
    pub fn set_children(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children_impl(node, children, false)
    }

    /// The fixed-order version of [`Self::set_children`] (#656). It attaches the children in the
    /// order given and never reorders the children of this node afterwards (for the fixed placement
    /// directly under a section heading. Pinned #657 / cloud #656 / WSL #658).
    pub fn set_children_ordered(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children_impl(node, children, true)
    }

    fn set_children_impl(&self, node: usize, children: Vec<FileItem>, ordered: bool) -> Vec<usize> {
        // Attaching children shifts the display index of the rows below. Fold away an inline rename
        // being edited (#1050) (left alone, the EDIT would stay floating over an unrelated row). A
        // lazy load arrives by asynchronous completion, so a route where the populate of another
        // node lands during an edit really exists.
        inline_edit::cancel(self.handle);
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        // Keep the selection on the same node even if the display index shifts by inserting
        // children.
        let prev_selected = current_selected_node(state);
        let (handles, count) = {
            let Some(model) = state.model.as_deref_mut() else {
                return Vec::new();
            };
            // For a tree model, receive the handles; for a flat model, a no-op.
            let handles = match model.as_tree_mut() {
                Some(tree) if ordered => tree.set_node_children_ordered(node, children),
                Some(tree) => tree.set_node_children(node, children),
                None => {
                    model.set_children(node, children);
                    Vec::new()
                }
            };
            (handles, model.count())
        };
        sync_model_layout(state);
        state.selection.set_count(count);
        restore_selection_to_node(state, prev_selected);
        update_scrollbar(self.handle, state);
        self.invalidate();
        handles
    }
}

impl Drop for ItemListView {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}

// ============================================================
// Window class / message handling
// ============================================================

fn ensure_class_registered() {
    CLASS_ONCE.call_once(|| unsafe {
        let instance =
            windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default();
        let wc = windows::Win32::UI::WindowsAndMessaging::WNDCLASSW {
            // Add `CS_DBLCLKS` to receive double-click expansion of tree nodes.
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            // Set an arrow cursor so that the resize cursor at the window edge does not linger
            // inside the view.
            hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                None,
                windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
            )
            .unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

/// Takes out a mutable reference to the `ViewState` stored in GWLP_USERDATA.
///
/// It assumes a single UI thread and no re-entrancy, and is used only in short scopes.
unsafe fn state_mut<'a>(hwnd: HWND) -> Option<&'a mut ViewState> {
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewState).as_mut() }
}

/// Whether `hwnd` is the window class of this view ([`CLASS_NAME`]).
///
/// Used before reading the `GWLP_USERDATA` of an `HWND` received from outside the view as a
/// [`ViewState`]. The value of a destroyed `HWND` can be reused by another window, so reading it
/// without checking the class would misread the state that another class placed in the same spot
/// (`TabState` and the like) as a `ViewState`.
fn is_item_list_view(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return false;
    }
    // The class name is defined in the single place `CLASS_NAME`. The literal is not held twice.
    let expected = unsafe { CLASS_NAME.as_wide() };
    expected == &buf[..len as usize]
}

fn current_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi > 0 { dpi } else { 96 }
}

/// Makes the non-client area (the standard scroll bar) follow the theme.
/// The colors of item rows and the header are self-painted with `Palette`, so this is for the
/// scroll bar.
fn apply_window_dark_mode(hwnd: HWND, is_dark: bool) {
    crate::presentation::dark_mode::allow_dark_mode_for_window(hwnd, is_dark);
    let sub_class = if is_dark {
        w!("DarkMode_Explorer")
    } else {
        w!("Explorer")
    };
    unsafe {
        let _ = SetWindowTheme(hwnd, sub_class, PCWSTR::null());
    }
}

/// Creates the font from the theme's font settings, scaled at the given DPI.
fn create_font(theme: &Theme, dpi: u32) -> Result<HFONT, windows::core::Error> {
    use crate::presentation::theme::TextStyle;

    // The list view body is the type ramp's Body (Segoe UI Variable Text 14px).
    // dpi is a value resolved specifically for this view, so the argument is used rather than
    // theme.dpi.
    let font = crate::presentation::theme::typography::create_font(
        TextStyle::Body,
        dpi,
        theme.font_family.as_deref(),
        theme.font_size,
    );
    if font.is_invalid() {
        Err(windows::core::Error::from_thread())
    } else {
        Ok(font)
    }
}

/// Sets the range, page and position of the vertical scroll bar based on item count × row height.
fn update_scrollbar(hwnd: HWND, state: &ViewState) {
    let si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: state.layouter.content_height(),
        nPage: state.rows_viewport_height() as u32,
        nPos: state.layouter.scroll_offset(),
        nTrackPos: 0,
    };
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &si, true);
    }
}

/// The window procedure itself.
///
/// The message handling proper is done by [`dispatch`]; here, after handling, it looks at the
/// change of the command target and notifies the parent (#677). The messages that can change the
/// selection are diverse — clicks, keys, select all and so on — so instead of adding a notification
/// to each handler, the difference is checked at one exit.
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = unsafe { dispatch(hwnd, msg, wparam, lparam) };
    unsafe { notify_command_target_if_changed(hwnd) };
    // Notification to assistive technology (#802 / #1223). As with
    // `notify_command_target_if_changed`, the side that made the change is not made to remember the
    // notification; the current value is derived after every message and compared with the previous
    // one. A change from outside the view (`set_model` and the like) also involves a repaint, so it
    // is picked up here by the following `WM_PAINT`. The difference is taken only once and handed
    // to both MSAA (WinEvent) and UIA (taking it twice would leave the second empty).
    let a11y = accessible::pending_events(hwnd);
    if a11y.any() {
        accessible::notify_changes(hwnd, &a11y);
        uia::notify_changes(hwnd, &a11y);
    }
    result
}

/// Sends `ILVN_COMMAND_TARGET_CHANGED` if the summary of the command target has changed since the
/// last notification.
///
/// `notify_parent` sends synchronously to the parent, and the parent reads this view back inside it
/// (recomputing which commands are enabled). That is why the borrow of `ViewState` is closed before
/// notifying.
unsafe fn notify_command_target_if_changed(hwnd: HWND) {
    let summary = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let summary = command_target_summary(state);
        if state.last_command_target == summary {
            return;
        }
        state.last_command_target = summary;
        summary
    };
    let _ = summary;
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_COMMAND_TARGET_CHANGED);
}

unsafe extern "system" fn dispatch(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        // The info tip (#896) exists only while "the mouse is resting over a row". Every sign that
        // the user did something (a click, key input, scrolling, loss of focus, resizing, leaving)
        // is folded away here in one place. Movement between rows itself is handled by apply_hot.
        if matches!(
            msg,
            WM_LBUTTONDOWN
                | WM_LBUTTONDBLCLK
                | WM_RBUTTONDOWN
                | WM_RBUTTONDBLCLK
                | WM_MBUTTONUP
                | WM_KEYDOWN
                | WM_MOUSEWHEEL
                | WM_VSCROLL
                | WM_KILLFOCUS
                | WM_CONTEXTMENU
                | WM_SIZE
                | WM_MOUSELEAVE
        ) && let Some(state) = state_mut(hwnd)
        {
            cancel_info_tip(hwnd, state);
        }
        // **Only the keyboard can enter** the keyboard focus on a group heading (#1292). The moment
        // the mouse is pressed it is always dropped, and afterwards the current row of the
        // selection returns to being the focus. Scattering it over the individual click handlers
        // (row selection, heading toggle, rubber band, D&D) would leak every time an entry point is
        // added.
        //
        // **When it is dropped, a repaint is requested here too.** A later handler does not always
        // invalidate — a right click that hits no row just falls through to `DefWindowProcW`, and a
        // right-drag candidate takes the capture and returns early. If only the state were dropped
        // first, the focus frame of the old heading would remain on screen.
        if matches!(
            msg,
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK
        ) && let Some(state) = state_mut(hwnd)
            && group_focus::clear(state)
        {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
        match msg {
            WM_NCCREATE => {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            // An inquiry from assistive technology (#802). Only `OBJID_CLIENT` exposes the contents
            // of the client area (the rows); the window frame (`OBJID_WINDOW`), the caret and the
            // like are left to the default standard objects. An inquiry from assistive technology.
            // MSAA (#802) and native UIA (#1223) coexist, and are dispatched by the object id the
            // client requested.
            WM_GETOBJECT if lparam.0 as i32 == OBJID_CLIENT.0 => {
                accessible::on_get_object(hwnd, wparam)
            }
            WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
                uia::on_get_object(hwnd, wparam, lparam)
            }
            WM_ERASEBKGND => LRESULT(1), // all painted in WM_PAINT; do nothing, to avoid flicker
            WM_PAINT => {
                if let Some(state) = state_mut(hwnd) {
                    // The only place that arms the debounce of the always-on autofit (#1829). The
                    // side that sets the mark (`sync_model_layout` / `relabel_headers`) has no
                    // `hwnd`, and a route where the content or the columns changed always
                    // invalidates and comes here. It does not come while hidden, but the mark
                    // remains, so it fits when the view appears.
                    autofit::arm_if_dirty(hwnd, state);
                    // Bring the match set of the match markers (#2294) to the current state. If it
                    // changed, the band is invalidated, so call it before `BeginPaint` (before the
                    // update region is settled).
                    scroll_markers::refresh(hwnd, state);
                    renderer::paint(hwnd, state);
                } else {
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            // The EDIT background and text color of the inline rename (#899). The EDIT is not
            // self-painted, so following dark/light is done with this brush and text color.
            //
            // The ground is not `Palette::bg` but [`inline_edit::ground`] (#1430). The EDIT draws
            // text on an opaque background, so what actually paints the row rectangle is **not the
            // brush but the `SetBkColor` here**, and if only this stayed the ground color, the
            // inside of the edit frame alone would show white on a row of an alternating row color
            // band.
            WM_CTLCOLOREDIT => {
                let colors = state_mut(hwnd).and_then(|s| {
                    inline_edit::brush(s).map(|b| (b, s.palette.text, inline_edit::ground(s)))
                });
                match colors {
                    Some((brush, text, bg)) => {
                        let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                        SetTextColor(hdc, text);
                        windows::Win32::Graphics::Gdi::SetBkColor(hdc, bg);
                        LRESULT(brush.0 as isize)
                    }
                    None => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            // A request to finish the inline rename (posted by the EDIT's subclass).
            ILVM_INLINE_FINISH => {
                inline_edit::finish(hwnd, wparam.0 != 0, lparam.0 as i32);
                LRESULT(0)
            }
            m if m == ILVM_NAV_EDGE => {
                // If the heading focus (#1292) stayed, it would not pass on to the row movement
                // beneath it (handled the same as "a key that is not handled drops the heading and
                // goes to the normal handling" in WM_KEYDOWN).
                group_focus::drop_focus(hwnd);
                let (to_end, extend) = decode_nav_edge(wparam);
                if let Some(state) = state_mut(hwnd) {
                    input::handle_edge_nav(hwnd, state, to_end, extend);
                }
                // Release the borrow and then go through the same post-processing as WM_KEYDOWN.
                notify_after_key_nav(hwnd);
                LRESULT(0)
            }
            WM_SIZE => {
                if let Some(state) = state_mut(hwnd) {
                    let width = (lparam.0 & 0xFFFF) as i32;
                    let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                    // If the width changes, the answer of the always-on autofit (#1829) changes
                    // too. **The client width is the upper bound of the column width**
                    // (`autofit::fitted_width` → `clamp_width`), so a column stuck at the upper
                    // bound in a narrow pane stays truncated even when widened, and a column fitted
                    // in a wide pane stays sticking out of the screen when narrowed. Neither the
                    // content nor the column configuration changes, so unless the mark is set here,
                    // it never fits again while that list is being viewed.
                    let width_changed = width != state.client_width;
                    if width_changed {
                        autofit::mark_dirty(state);
                    }
                    state.viewport_height = height;
                    state.client_width = width;
                    state.layouter.set_viewport_height(height);
                    // If the width changes, the columns that fit change too (#1422). Widening
                    // brings back the columns that were hidden.
                    if width_changed {
                        refresh_auto_hide(state);
                    }
                    // Tree mode makes the name column follow the client width.
                    sync_tree_column_width(state);
                    // Grid mode reflects it because the number of columns changes with the width
                    // (#535).
                    sync_grid_layout(state);
                    update_scrollbar(hwnd, state);
                }
                // Make the inline rename being edited (#899) follow the new row position.
                inline_edit::reposition(hwnd);
                // Invalidate everything (#1967). The class style is only `CS_DBLCLKS`, and the
                // parent's layout also invalidates only the newly exposed band with
                // `DeferWindowPos`, so **the pixels of the client rectangle from before the
                // enlargement are retained as they are**. And the "correct look" of those pixels
                // has changed — the scroll position is rounded by the `clamp_scroll` of
                // `set_viewport_height`, and the width of the name column = the middle ellipsis of
                // labels also changes with `sync_tree_column_width`. Unless this is wrapped up, the
                // old drawing remains until something else invalidates everything (the asynchronous
                // resolution of icons and the like invalidates only per item, so it would be
                // partially overwritten and become even harder to read).
                //
                // No optimization limiting it to the retained region is introduced. All the other
                // mutators of this view wrap up with a full invalidation, and the `paint` side
                // draws limited to the update region with `GetUpdateRgn`.
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                // Resizing changes the visible range. It is not scrolling, so scrolling is not
                // touched.
                notify_viewport_changed(hwnd);
                LRESULT(0)
            }
            WM_VSCROLL => {
                if let Some(state) = state_mut(hwnd) {
                    handle_vscroll(hwnd, state, (wparam.0 & 0xFFFF) as u32);
                }
                inline_edit::reposition(hwnd);
                on_scroll_activity(hwnd);
                LRESULT(0)
            }
            // Ctrl+wheel changes the display tier (#883, following Explorer) and does not scroll.
            // The guard excludes the tree so that merely holding Ctrl in the tree, which has no
            // tiers, does not kill scrolling (excluded, it falls to the normal arm below and works
            // as before).
            WM_MOUSEWHEEL
                if wparam.0 & MK_CONTROL_BIT != 0
                    && state_mut(hwnd).is_some_and(|s| s.mode != ViewMode::Tree) =>
            {
                let wheel_delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                if shift_display_ladder(hwnd, wheel_delta) {
                    // Notify the parent only when the tier actually moved (turning further at
                    // either end is a no-op). The borrow is closed inside `shift_display_ladder`
                    // and is not held here.
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_ICON_SIZE_CHANGED);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                if let Some(state) = state_mut(hwnd) {
                    let wheel_delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    // The grid has a large cell height, and 3 cells per notch as they are would be
                    // too fast, so one step is made the equivalent of one row of the details
                    // display (the scaled ROW_HEIGHT) (#535).
                    let row_h = if state.mode == ViewMode::Grid {
                        (ROW_HEIGHT * state.dpi as i32 / 96).max(1)
                    } else {
                        state.metrics.row_height
                    };
                    let prev_offset = state.layouter.scroll_offset();
                    state
                        .layouter
                        .set_scroll_offset(prev_offset + wheel_offset_delta(wheel_delta, row_h));
                    sync_scroll_pos_scrolled(hwnd, state, prev_offset);
                }
                inline_edit::reposition(hwnd);
                on_scroll_activity(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == SCROLL_END_TIMER_ID => {
                on_scroll_end(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == AUTOSCROLL_TIMER_ID => {
                // The auto-scroll on edge hover uses the same timer for the rubber band (#838) and
                // D&D (#590) (they do not happen at the same time). Whichever is in progress
                // handles it.
                if !rubber_band::on_autoscroll_tick(hwnd) {
                    dnd::on_autoscroll_tick(hwnd);
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == SPRING_TIMER_ID => {
                dnd::on_spring_tick(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == INFOTIP_TIMER_ID => {
                // The hover dwell exceeded the threshold (#896).
                show_info_tip(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                // Advance the hover fade by one frame (#682).
                on_hover_fade_tick(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == INFOTIP_AUTOPOP_TIMER_ID => {
                if let Some(state) = state_mut(hwnd) {
                    cancel_info_tip(hwnd, state);
                }
                LRESULT(0)
            }
            // The always-on autofit (#1829). The changes to content and column configuration have
            // settled, so all columns are refit.
            WM_TIMER if wparam.0 == AUTOFIT_TIMER_ID => {
                autofit::run_pending(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                // While a column resize (#834) is in progress, follow the header border drag (top
                // priority).
                if state_mut(hwnd).is_some_and(|s| s.columns.resize.is_some()) {
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    update_column_resize(hwnd, x);
                    LRESULT(0)
                }
                // Follow the drag only while the internal D&D (#587) is in progress. Otherwise
                // default handling.
                else if state_mut(hwnd).is_some_and(|s| s.dnd.dragging) {
                    dnd::on_drag_move(hwnd, wparam.0);
                    LRESULT(0)
                }
                // While the rubber band (#838) is in progress, stretch the rectangle. No hover
                // tracking (because a selection is in progress).
                else if state_mut(hwnd).is_some_and(|s| rubber_band::is_active(s)) {
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    rubber_band::on_mouse_move(hwnd, x, y);
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| s.gesture.is_some()) {
                    // While a mouse gesture (#1436) is being tracked, accumulate the direction
                    // sequence. No hover tracking.
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    gesture::on_move(hwnd, x, y);
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| s.dnd.rdrag.is_some()) {
                    // Right button drag (#590): movement beyond the threshold starts a right drag.
                    dnd::maybe_begin_right_drag(hwnd);
                    LRESULT(0)
                } else {
                    // Tracking of the hover row (#731).
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    on_hover_move(hwnd, x, y);
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_MOUSELEAVE => {
                // When the cursor leaves the view, clear hover (#731). For the fade (#682) too,
                // "leaving" is treated the same as moving from row to row, and the previous row
                // fades out.
                if let Some(state) = state_mut(hwnd) {
                    state.hover.mouse_tracking = false;
                    set_hover_target(hwnd, state, None);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                // Confirm the column resize (#834) and notify the parent to save the column widths.
                if state_mut(hwnd).is_some_and(|s| s.columns.resize.is_some()) {
                    if finish_column_resize(hwnd) {
                        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_COLUMN_RESIZED);
                    }
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| s.dnd.dragging) {
                    dnd::finish_drag(hwnd, wparam.0);
                    LRESULT(0)
                } else if state_mut(hwnd).is_some_and(|s| rubber_band::is_active(s)) {
                    // Confirm the rubber band (#838). The selection is left as it is. The release
                    // position is reflected as the last rectangle, so it is passed here.
                    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    rubber_band::finish(hwnd, x, y);
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_SETCURSOR => {
                // During the internal D&D, whichever view receives it, source or target, set the
                // global drag cursor again (so that it is not reverted to the class cursor).
                // Otherwise leave it to the default handling.
                if is_drag_in_progress()
                    && let Some(cursor) = global_drag_cursor()
                {
                    SetCursor(Some(cursor));
                    LRESULT(1)
                } else if column_resize_cursor_wanted(hwnd) {
                    // Over a column border grip, or during a column resize, the left-right resize
                    // cursor (#834).
                    let cursor = LoadCursorW(None, IDC_SIZEWE).unwrap_or_default();
                    SetCursor(Some(cursor));
                    LRESULT(1)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_CAPTURECHANGED => {
                // When the capture is lost, safely abort the drag (clear the highlight, restore the
                // cursor). Discard a pending right button drag (#590). The column resize (#834) is
                // also aborted (the confirmation already took col_resize on the WM_LBUTTONUP side,
                // so what remains here is only abnormal cases such as an intercept. The width is
                // discarded rather than confirmed in the last reflected state).
                if let Some(state) = state_mut(hwnd) {
                    state.dnd.rdrag = None;
                    state.columns.resize = None;
                    // Also discard the tracking of the mouse gesture (#1436) (taken away before the
                    // release = not executed).
                    gesture::cancel(state);
                }
                dnd::cancel_drag(hwnd);
                // Also abort the rubber band (#838) and return to the selection at the start.
                rubber_band::cancel(hwnd);
                LRESULT(0)
            }
            m if m == ILVM_DRAG_OVER => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // wparam = whether it can be dropped (1 for yes). The auto-scroll runs regardless
                // of the answer.
                dnd::on_drag_over_target(hwnd, x, y, wparam.0 != 0);
                LRESULT(0)
            }
            m if m == ILVM_DRAG_LEAVE => {
                // Stop the auto-scroll and spring timers and clear the highlight (leaving the
                // target, drop confirmed).
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
                let _ = KillTimer(Some(hwnd), SPRING_TIMER_ID);
                if let Some(state) = state_mut(hwnd) {
                    state.dnd.autoscroll_dir = 0;
                    state.dnd.spring_target = None;
                    // Having left the view, return the arming (so that if the drag left without the
                    // destination list arriving, the spring does not stay dead when it comes back
                    // to this view, #902).
                    state.dnd.spring_disarmed = false;
                    if state.dnd.drop_highlight != DropHighlight::None {
                        state.dnd.drop_highlight = DropHighlight::None;
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                // Take focus so that wheel scrolling and key input can be received.
                let _ = SetFocus(Some(hwnd));
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // The note (#1737) from the previous press is no longer needed unless this press is
                // the first strike of a double-click. It is noted again only just before
                // `handle_click` below.
                if let Some(state) = state_mut(hwnd) {
                    state.pre_modifier_click = None;
                }
                // If the grip of a column header border is grabbed, start a column resize (#834).
                // It is checked before the sort decision, so that on the border resizing takes
                // priority and no sort happens.
                if let Some(col) = state_mut(hwnd).and_then(|s| resize_target_at(s, x, y)) {
                    begin_column_resize(hwnd, col, x);
                    return LRESULT(0);
                }
                let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                // A click on a column header is a sort request (#540 Phase 2). Compute the toggle,
                // set it pending, release the borrow and then notify the parent. It does not
                // proceed to the row click handling (selection change, D&D).
                if header_click_to_pending_sort(hwnd, x, y, ctrl) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_HEADER_CLICK);
                    return LRESULT(0);
                }
                // A click on a group heading row collapses/expands (#880). A heading row is not "a
                // blank area with no rows", so unless it is dealt with before the start decision of
                // the rubber band (#838), a rectangle selection would start when dragging from a
                // heading.
                if view_ops::toggle_group_header_at(hwnd, x, y) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
                    return LRESULT(0);
                }
                // Internal D&D (#587): when pressed on a row, wait with DragDetect for movement
                // beyond the threshold. Once beyond it, start the drag without doing the normal
                // click (selection change), and keep the multiple selection.
                let grabbed = state_mut(hwnd).and_then(|s| dnd::drag_candidate_index(s, x, y));
                if let Some(grabbed) = grabbed {
                    let mut pt = POINT { x, y };
                    let _ = ClientToScreen(hwnd, &mut pt);
                    if DragDetect(hwnd, pt).as_bool() {
                        // Settle the payload (if nothing is checked, select the grabbed row alone)
                        // and then branch.
                        if let Some(state) = state_mut(hwnd)
                            && !state.selection.has_any_checked()
                        {
                            state.selection.select_single(grabbed);
                        }
                        // Items that cannot be a transfer source do not start a drag (#656):
                        // - Synthetic containers with no real entity (byte stream) (the service
                        //   roots of the cloud section, SharePoint site nodes, OneDrive
                        //   placeholders)
                        // - Drive roots (C:\ and the like. Like Explorer, copy/move is not
                        //   possible)
                        // Real folders and files can be grabbed as before.
                        //
                        // **Only the rows of the Pinned section are an exception** (#1899). What is
                        // grabbed there is a registration record, not the real entity it refers to,
                        // so if `C:\` or the root of a cloud service is pinned, a row would result
                        // that "can be pinned but only cannot be reordered". The exception goes
                        // only as far as "making it grabbable" and does not change that it cannot
                        // be a transfer source — the branch below goes straight to the manual
                        // internal D&D without creating an OLE drag (`CF_HDROP`), so even if
                        // dropped outside the section the existing gatekeepers (roots: #1164 /
                        // synthetic containers: no source can be built) stop it.
                        let pinned_row = dnd::grabbed_pinned_row(hwnd);
                        let is_undraggable = state_mut(hwnd).is_some_and(|s| {
                            s.model
                                .as_deref()
                                .and_then(|m| m.item_at(grabbed))
                                .is_some_and(|it| blocks_drag_start(&it.path, pinned_row))
                        });
                        if is_undraggable {
                            // select_single changed the selection, so repaint the row highlight and
                            // then leave (unlike begin_drag/handle_click, this branch does not go
                            // through a repaint).
                            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                                Some(hwnd),
                                None,
                                false,
                            );
                            return LRESULT(0);
                        }
                        // Local uses CF_HDROP; non-local (cloud/archive) uses a custom IDataObject
                        // with delayed rendering for an OLE drag (the OS dispatches both external
                        // and internal, #597). Only when neither can be made does it fall back to
                        // the manual internal D&D.
                        //
                        // **A pinned row that cannot be a transfer source does not try OLE**
                        // (#1899). If `CF_HDROP` were created here, the pin of a drive root would
                        // go out as "a drag of `C:\`" — dropping it on another volume would copy
                        // the whole drive. With the manual internal D&D, the resolution of the
                        // destination closes into either a reorder or an existing gatekeeper.
                        let record_only = state_mut(hwnd).is_some_and(|s| {
                            s.model
                                .as_deref()
                                .and_then(|m| m.item_at(grabbed))
                                .is_some_and(|it| record_only_drag(&it.path, pinned_row))
                        });
                        if record_only || !dnd::try_begin_external_drag(hwnd, false) {
                            dnd::begin_drag(hwnd, grabbed);
                        }
                        return LRESULT(0);
                    }
                }
                let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                let shift = wparam.0 & MK_SHIFT_BIT != 0;
                // Modifier-key click in the tree (#1468): `Alt` = a new tab, `Ctrl` = the other
                // pane. It does not move the selection (= navigate) and only hands the target node
                // to the parent — by the same convention as the middle click (#1418), it can be
                // sent any number of times without moving the highlight.
                //
                // **This must come after the D&D branch.** `Ctrl+drag` is the shell's standard
                // "copy" modifier, and the `DragDetect` above picks up the move beyond the
                // threshold and enters the external/internal D&D. If the decision were moved
                // earlier, a `Ctrl+drag` from the tree would turn into "open in the other pane" and
                // a copy could not be started. What falls through to here is only a press
                // **released below the threshold** = a click.
                //
                // `Alt` does not ride in `wparam` (`MK_*` covers only Ctrl/Shift/buttons), so it is
                // read with `GetKeyState`. The decision itself is held by
                // [`modifier_click_action`], and here only the pressed state is handed over.
                if state_mut(hwnd).is_some_and(|s| s.mode == ViewMode::Tree) {
                    let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                    if let Some(action) = modifier_click_action(ctrl, alt) {
                        let hit = state_mut(hwnd).and_then(|s| {
                            let index = s.layouter.hit_test(x, y)?;
                            let node = s
                                .model
                                .as_deref()
                                .and_then(|m| m.as_tree())
                                .and_then(|t| t.node_at_visible(index))?;
                            s.pending_modifier_click = Some((node, action));
                            Some(())
                        });
                        if hit.is_some() {
                            notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_TREE_MODIFIER_CLICK);
                            return LRESULT(0);
                        }
                        // When no row is hit (a blank area), no notification is sent and it falls
                        // to the normal blank-area click.
                    }
                }
                // Rubber band (#838): when pressed on a blank area with no rows, as with the
                // internal D&D, wait with `DragDetect` for movement beyond the threshold. If beyond
                // it, a rectangle selection; if released without exceeding, it falls to the
                // `handle_click` below (= deselect by a blank-area click).
                if state_mut(hwnd).is_some_and(|s| rubber_band::can_start(s, x, y)) {
                    let mut pt = POINT { x, y };
                    let _ = ClientToScreen(hwnd, &mut pt);
                    if DragDetect(hwnd, pt).as_bool() {
                        rubber_band::begin(hwnd, x, y, ctrl);
                        return LRESULT(0);
                    }
                }
                if let Some(state) = state_mut(hwnd) {
                    // A modifier click rewrites even the checks (#600). If this modifier
                    // combination has a double-click assignment, note the state so that it can be
                    // restored when the second strike proceeds to the command (#1737). If there is
                    // no assignment, the second strike is the usual activation as before, so
                    // nothing is noted.
                    if state.mode != ViewMode::Tree && (ctrl || shift) {
                        let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                        let mods = binding::Modifiers { ctrl, shift, alt };
                        if binding::double_click_command(mods).is_some() {
                            state.pre_modifier_click = Some((
                                state.selection.snapshot(),
                                state.selection.structure_epoch(),
                            ));
                        }
                    }
                    input::handle_click(hwnd, state, x, y, ctrl, shift);
                }
                // Release the borrow and then notify the parent of the tree expand request (lazy
                // populate).
                notify_expand_if_pending(hwnd);
                // When the expanded/collapsed state changed, notify the parent so that the tree
                // watching follows again (#537).
                notify_tree_expansion_changed_if_pending(hwnd);
                // When the selected node changes in tree mode, notify the parent (drives
                // navigation).
                notify_tree_select_if_changed(hwnd);
                // A click (Shift range selection and the like) can cause focus-following scrolling,
                // so notify.
                notify_viewport_changed(hwnd);
                LRESULT(0)
            }
            WM_SETFOCUS => {
                // If the app was deactivated during an inline rename (#899) and focus was returned
                // to the list on coming back, hand it over to the EDIT (as it is, key input would
                // be eaten as list commands). Once delegated, it ends here.
                if inline_edit::refocus_if_parked(hwnd) {
                    return LRESULT(0);
                }
                // The counterpart of the native ListView's NM_SETFOCUS. The parent uses it to
                // switch the active pane. During an instant filter (#642), if there is no visible
                // focus row, select the first visible row (creating a starting point for the case
                // where the pre-filter focus row is hidden).
                if let Some(state) = state_mut(hwnd) {
                    ensure_filter_focus(state);
                }
                // Redraw the selection highlight in the active color.
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                notify_focus_gained(hwnd);
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                // When focus is lost, redraw the selection highlight in the inactive color (grayed
                // out).
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            // Middle click (#1418). When released over a row, hand that row to the parent as the
            // target of "open in a new background tab".
            //
            // It is decided on **the release side**, not the press (the same convention as closing
            // with the left button and the middle click on the tab bar). Focus is not moved — it is
            // an operation that does not change what is visible, so as to avoid only the hand
            // jumping. If no row is hit, no notification is sent and it is passed to
            // `DefWindowProcW`.
            //
            // The mode branch is in this one place. The tree resolves the display index down to the
            // node handle before storing it (the key of the `item_map` the parent looks up is the
            // node, and a display index cannot look it up).
            WM_MBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                let hit = state_mut(hwnd).and_then(|s| {
                    let index = s.layouter.hit_test(x, y)?;
                    let target = if s.mode == ViewMode::Tree {
                        s.model
                            .as_deref()
                            .and_then(|m| m.as_tree())
                            .and_then(|t| t.node_at_visible(index))?
                    } else {
                        index
                    };
                    s.pending_middle_click = Some(target);
                    Some(())
                });
                if hit.is_some() {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_MIDDLE_CLICK);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            // **A double-click (`WM_RBUTTONDBLCLK`) is also treated the same as a press** (#1436).
            // The class has `CS_DBLCLKS` (for double-click expansion in the tree), so if gestures
            // are drawn in quick succession the second press arrives as this one. Passing it to the
            // default handling would not start tracking, and the right-click menu would open at the
            // release position.
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
                let _ = SetFocus(Some(hwnd));
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // Right button drag (#590): when pressed on a drag candidate row, put it in a
                // pending state and wait for movement (DragDetect is for the left button only, so
                // the threshold is detected by itself). If released below the threshold, it falls
                // to a normal right click (context menu) (handled in WM_RBUTTONUP).
                //
                // If the mouse gesture (#1436) is enabled, a press that is not a drag candidate
                // (and, when `on_items = "gesture"`, a press on a candidate row too) is sent to
                // gesture tracking. If released without a single stroke being established, it falls
                // to the same right click as if it had not been split off here (`gesture::finish`).
                // The rule of dispatch is in the one place `gesture::route_press`.
                let grabbed = state_mut(hwnd).and_then(|s| dnd::drag_candidate_index(s, x, y));
                let mut start = POINT { x, y };
                let _ = ClientToScreen(hwnd, &mut start);
                let route = gesture::route_press_from_config(grabbed.is_some());
                if let Some(grabbed) = grabbed {
                    if route == gesture::Press::Gesture {
                        gesture::arm(hwnd, start, Some(grabbed));
                        return LRESULT(0);
                    }
                    if let Some(state) = state_mut(hwnd) {
                        state.dnd.rdrag = Some((start, grabbed));
                    }
                    SetCapture(hwnd);
                    return LRESULT(0);
                }
                // Not a drag candidate (blank area/checkbox/expand glyph/..): as before, select +
                // let DefWindowProc raise WM_CONTEXTMENU to the parent.
                if let Some(state) = state_mut(hwnd)
                    && let Some(index) = state.layouter.hit_test(x, y)
                {
                    state.selection.select_single(index);
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                }
                if route == gesture::Press::Gesture {
                    gesture::arm(hwnd, start, None);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_RBUTTONUP => {
                // If a mouse gesture (#1436) is being tracked, end it. If not a single stroke was
                // established, it is a normal right click (the menu at the press point, the same as
                // the pending right drag below).
                if let Some(release) = gesture::finish(hwnd) {
                    match release {
                        gesture::Release::Command(id) => gesture::run_command(hwnd, id),
                        gesture::Release::Unassigned => {}
                        gesture::Release::Click { start, grabbed } => {
                            open_context_menu_at_press(hwnd, start, grabbed);
                        }
                    }
                    return LRESULT(0);
                }
                // A pending right button drag released below the threshold = a normal right click.
                // Release the capture, select the pressed row alone and fire the context menu
                // (WM_CONTEXTMENU) by hand (while pending, WM_RBUTTONUP is received through the
                // capture and DefWindowProc does not produce it).
                //
                // **What is put on `WM_CONTEXTMENU` is the press point (`start`), not the release
                // position** (#1742 review P2). What is selected is the pressed row (`grabbed`), so
                // if the release position were put on it, the receiver's hit test again would
                // **point at a node different from the selection** — pressing near a row border and
                // moving only below the threshold before releasing would make the menu's contents
                // (the target of user commands, the Pinned decision) follow the row at the release
                // position, while commands that act on the selection such as
                // `IDM_TAB_OPEN_IN_NEW_TAB` follow the pressed row, so **the target splits within
                // the same menu**. If the release position is a blank area, in the tree the menu
                // itself would not appear. If the press point and the selection are aligned to the
                // same row, a hit test again always lands on the same node.
                let pending = state_mut(hwnd).and_then(|s| s.dnd.rdrag.take());
                if let Some((start, grabbed)) = pending {
                    let _ = ReleaseCapture();
                    open_context_menu_at_press(hwnd, start, Some(grabbed));
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONDBLCLK => {
                let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                // A double-click on a column border autofits that column (#1499). It is placed
                // **before the sort decision** — the border is also inside the column header band,
                // so placed after it, the `header_click_to_pending_sort` below would eat it first
                // and what was meant as hitting the border would become a sort (the actual behavior
                // before #1499). That is, the same order as `WM_LBUTTONDOWN`, which looks at the
                // start of a resize before the sort, is kept for the double-click too.
                if let Some(col) = state_mut(hwnd)
                    .and_then(|s| resize_target_at(s, x, y).and_then(|i| column_id_at(s, i)))
                    && autofit::autofit(hwnd, autofit::Target::One(col))
                {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_COLUMN_RESIZED);
                    return LRESULT(0);
                }
                // A double-click on a column header (a quick re-click on the same column) is
                // treated as a sort toggle, not as activation (opening a file). This makes fast and
                // slow re-clicks behave the same (#540 P2). Ctrl+double-click (a quick
                // Ctrl+re-click) is also the same secondary key operation as `WM_LBUTTONDOWN`.
                let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                if header_click_to_pending_sort(hwnd, x, y, ctrl) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_HEADER_CLICK);
                    return LRESULT(0);
                }
                // A re-click on a group heading row is also treated as collapse/expand (#880). If
                // this is dropped, the second strike of a quick double press arrives as
                // `WM_LBUTTONDBLCLK`. For a heading row `hit_test` is `None` (a heading is not an
                // item), so in the decision below it looks like "a blank area of the list", and if
                // the setting is on, just pressing a heading repeatedly would jump to the parent
                // folder (#1506. At the time of
                // #880, `notify_activated` activated the focus row regardless of the hit test, so the
                // same accident happened in a different form: `..` would open). As with the sort of
                // the column header (just above), fast and slow re-clicks are made to behave the
                // same.
                if view_ops::toggle_group_header_at(hwnd, x, y) {
                    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GROUP_CHANGED);
                    return LRESULT(0);
                }
                // A double-click in the content pane (List/Grid, #535) notifies the parent of
                // activation if over a row, or of "go up" (#1506) if over a blank area. **If a
                // modifier key (Ctrl/Shift/Alt) is pressed and `[navigation.double_click]` has an
                // assignment, that command is executed instead of activation (#1737)**. In the
                // first strike's `WM_LBUTTONDOWN`, Ctrl (selection toggle) and Shift (range
                // selection) have rewritten even the checks, so the target is aligned again (the
                // rule is in `ItemListController::on_modifier_dblclick_command`). The Enter
                // (VK_RETURN) route and UIA Invoke do not pass through here, so they are out of
                // scope. The dispatch is decided in one place by `input::dblclick_action`, and here
                // only the result is carried.
                //
                // The notification is sent after the borrow of `ViewState` is released (the parent
                // handler borrows it again). The decision is made first because the
                // `handle_dblclick` below moves the display index along with expansion **in the
                // tree** — the index is not carried now so the result would not change, but the
                // order "the decision is made with the state at the time of the click" is fixed
                // here.
                let ctrl = wparam.0 & MK_CONTROL_BIT != 0;
                let shift = wparam.0 & MK_SHIFT_BIT != 0;
                let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                let mods = binding::Modifiers { ctrl, shift, alt };
                let action = state_mut(hwnd).and_then(|s| {
                    input::dblclick_action(
                        s.mode,
                        input::in_column_header(s, y),
                        s.layouter.hit_test(x, y),
                        mods,
                        binding::double_click_command,
                    )
                });
                if let Some(state) = state_mut(hwnd) {
                    input::handle_dblclick(hwnd, state, x, y);
                }
                notify_expand_if_pending(hwnd);
                notify_tree_expansion_changed_if_pending(hwnd);
                notify_tree_select_if_changed(hwnd);
                notify_viewport_changed(hwnd);
                match action {
                    Some(input::DblClickAction::Notify(code)) => {
                        notify_parent(hwnd, ctrl_id_of(hwnd), code);
                    }
                    Some(input::DblClickAction::Command { index, id }) => {
                        // Return the selection and checks that the first strike rewrote to the
                        // noted state, and then highlight the row alone
                        // (`on_modifier_dblclick_command`). The parent notification of the
                        // selection change (`ILVN_COMMAND_TARGET_CHANGED`) is sent by
                        // `notify_command_target_if_changed` at the exit of `wnd_proc` after
                        // looking at the difference — it arrives before the posted `WM_COMMAND`, so
                        // the command runs on the realigned target.
                        if let Some(state) = state_mut(hwnd) {
                            let epoch = state.selection.structure_epoch();
                            let before = state
                                .pre_modifier_click
                                .take()
                                .filter(|(_, e)| *e == epoch)
                                .map(|(snapshot, _)| snapshot);
                            let _ = ItemListController::on_modifier_dblclick_command(
                                &mut state.selection,
                                before.as_ref(),
                                index,
                            );
                        }
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                        gesture::run_command(hwnd, id);
                    }
                    None => {}
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                // Esc during the internal D&D (#587) aborts the drag.
                if vk == VK_ESCAPE.0 && state_mut(hwnd).is_some_and(|s| s.dnd.dragging) {
                    let _ = ReleaseCapture();
                    dnd::cancel_drag(hwnd);
                    return LRESULT(0);
                }
                // Esc during the rubber band (#838) likewise aborts it and returns to the selection
                // at the start. Re-entry through the `WM_CAPTURECHANGED` that `ReleaseCapture`
                // induces is a no-op.
                if vk == VK_ESCAPE.0 && state_mut(hwnd).is_some_and(|s| rubber_band::is_active(s)) {
                    let _ = ReleaseCapture();
                    rubber_band::cancel(hwnd);
                    return LRESULT(0);
                }
                // Key operations on a group heading (#1292). While a heading has focus, Enter /
                // Space are also routed to the heading toggle, so this is decided before the
                // activation of a row (VK_RETURN). A key that is not handled drops the heading
                // focus here and falls to the normal handling.
                if group_focus::handle_keydown(hwnd, vk) {
                    notify_viewport_changed(hwnd);
                    return LRESULT(0);
                }
                // Enter / Backspace do not change the selection state and notify the parent as
                // activation / go up (the counterparts of the native LV's NM_RETURN /
                // LVN_KEYDOWN(VK_BACK)).
                if vk == VK_RETURN.0 {
                    notify_activated(hwnd);
                    return LRESULT(0);
                }
                if vk == VK_BACK.0 {
                    notify_backspace(hwnd);
                    return LRESULT(0);
                }
                // ←/→ (#1482). The view only sends the fact, and the parent looks at the setting
                // and the pane to use it. The borrow is released after only the decision, and then
                // it notifies (because the parent handler borrows it again).
                let side_arrow = state_mut(hwnd).and_then(|state| {
                    let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                    input::side_arrow_notification(
                        vk,
                        state.mode,
                        state.layouter.group_layout().is_some(),
                        shift,
                        ctrl,
                    )
                });
                if let Some(code) = side_arrow {
                    notify_parent(hwnd, ctrl_id_of(hwnd), code);
                    return LRESULT(0);
                }
                if let Some(state) = state_mut(hwnd) {
                    input::handle_keydown(hwnd, state, vk);
                }
                notify_after_key_nav(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                // Cut off the tree handed to UIA while `ViewState` is still alive (#1223). After
                // `GWLP_USERDATA` is set to 0, the runtime ID cannot be looked up from the provider
                // and it misses.
                uia::on_destroy(hwnd);
                let _ = KillTimer(Some(hwnd), SCROLL_END_TIMER_ID);
                let _ = KillTimer(Some(hwnd), AUTOSCROLL_TIMER_ID);
                let _ = KillTimer(Some(hwnd), SPRING_TIMER_ID);
                let _ = KillTimer(Some(hwnd), INFOTIP_TIMER_ID);
                let _ = KillTimer(Some(hwnd), INFOTIP_AUTOPOP_TIMER_ID);
                let _ = KillTimer(Some(hwnd), HOVER_FADE_TIMER_ID);
                let _ = KillTimer(Some(hwnd), AUTOFIT_TIMER_ID);
                // Revoke the IDropTarget registration of the external drop (#588) (symmetric with
                // new_with_mode).
                let _ = windows::Win32::System::Ole::RevokeDragDrop(hwnd);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewState;
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let mut state = Box::from_raw(ptr);
                    let _ = DeleteObject(state.font.into());
                    // The EDIT background brush (#899) for when the view is destroyed during an
                    // edit. The child window itself goes away when the parent is destroyed, but a
                    // GDI brush leaks unless it is released explicitly.
                    if let Some(brush) = inline_edit::take_brush(&mut state) {
                        let _ = DeleteObject(brush.into());
                    }
                    // image_list (system-shared) is not destroyed. Only the self-created
                    // custom_image_list is destroyed.
                    if let Some(list) = state.custom_image_list {
                        let _ = ImageList_Destroy(Some(list));
                    }
                    drop(state);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Handles a WM_VSCROLL command and updates the scroll position.
fn handle_vscroll(hwnd: HWND, state: &mut ViewState, command: u32) {
    let mut si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_ALL,
        ..Default::default()
    };
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetScrollInfo(hwnd, SB_VERT, &mut si);
    }
    let row_h = state.metrics.row_height;
    let page = state.rows_viewport_height();
    let pos = si.nPos;
    let cmd = command as i32;
    let new_pos = if cmd == SB_TOP.0 {
        0
    } else if cmd == SB_BOTTOM.0 {
        state.layouter.max_scroll_offset()
    } else if cmd == SB_LINEUP.0 {
        pos - row_h
    } else if cmd == SB_LINEDOWN.0 {
        pos + row_h
    } else if cmd == SB_PAGEUP.0 {
        pos - page
    } else if cmd == SB_PAGEDOWN.0 {
        pos + page
    } else if cmd == SB_THUMBTRACK.0 || cmd == SB_THUMBPOSITION.0 {
        si.nTrackPos
    } else {
        pos
    };
    let prev_offset = state.layouter.scroll_offset();
    state.layouter.set_scroll_offset(new_pos);
    sync_scroll_pos_scrolled(hwnd, state, prev_offset);
}

/// When focus enters during an instant filter (#642), creates a starting point if there is no
/// visible focus row.
///
/// If the pre-filter focus row is hidden, `current` becomes `None`, and even after moving focus to
/// the list there is no starting point for the highlight and arrow movement. If there is a visible
/// existing selection, the focus is moved to it; otherwise the first visible row (avoiding `..`) is
/// selected alone and focused. It does nothing when the filter is off, when there is already a
/// focus row, or for an empty list (it does not interfere with normal operation).
///
/// It works the same for the filtering of the tree (#1447) (`TreeItemModel::is_filtered`). The
/// selection is placed without notification, so no movement happens in the tree either.
fn ensure_filter_focus(state: &mut ViewState) {
    // Decide the target row inside a block that closes the model borrow, and take out only owned
    // values (the selection is borrowed mutably later).
    let target: Option<(usize, bool)> = {
        let Some(model) = state.model.as_deref() else {
            return;
        };
        if !model.is_filtered() || state.selection.current().is_some() {
            return;
        }
        let count = model.count();
        if count == 0 {
            return;
        }
        if let Some(first_sel) = state.selection.selected_indices().first().copied() {
            // 可視の既存選択へフォーカスのみ寄せる（選択は変えない）。
            Some((first_sel, false))
        } else {
            // 可視選択が無い: 先頭の可視行（`..` 以外を優先）を単独選択＋フォーカス。
            let idx = (0..count)
                .find(|&i| {
                    model
                        .item_at(i)
                        .map(|it| it.file_type != crate::domain::file_system::FileType::ParentDir)
                        .unwrap_or(false)
                })
                .unwrap_or(0);
            Some((idx, true))
        }
    };
    if let Some((idx, single)) = target {
        if single {
            state.selection.select_single(idx);
        } else {
            state.selection.set_focus(idx);
        }
        let offset = state.layouter.offset_to_reveal(idx);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
        }
    }
}

/// 現在ハイライト選択中のノードハンドル（ツリーモードのみ。フラット/未選択は `None`）。
fn current_selected_node(state: &ViewState) -> Option<usize> {
    let idx = state.selection.current()?;
    state
        .model
        .as_deref()
        .and_then(|m| m.as_tree())
        .and_then(|t| t.node_at_visible(idx))
}

/// 構造変更（子追加・展開・折り畳み・取り外し）後に、変更前の選択ノードを新しい表示 index へ
/// 追従させる。ツリーは index で選択を保持するため、子の挿入で index がズレると別ノードを
/// 選択してしまうのを防ぐ（ネイティブ TreeView の HTREEITEM 安定選択の代替）。
///
/// **不可視になった場合は据え置かない**（PR #1825 レビュー P2）。据え置くと、その index へ
/// 繰り上がってきた**別のノード**が選択された状態になる——範囲外なら `set_count` が落とすので、
/// 畳んだ結果ちょうど収まるときだけ静かに別ノードへ移り、`Shift+F10` や矢印の対象もそちらへ
/// 変わる。着地の決め方は [`TreeItemModel::selection_landing`] が持つ（最寄りの可視祖先）。
///
/// 折りたたみの経路はここへ全部集まる——▼ の glyph クリック（`on_tree_toggle` の
/// `select == false`）・`collapse_node`・`collapse_all_nodes`（#1752）・`reset_node_children`。
/// ここで直さないと、同じ規則を経路の数だけ書くことになる。
///
/// **着地したノードを `TreeUiState::last_selected_node` にも同期する**（PR #1825 再レビュー）。
/// ここはプログラム的な着地なので、[`ItemListView::select_node`] と同じく通知の基準を進めて
/// おく必要がある。置き去りにすると、glyph クリックの直後に同じ `WM_LBUTTONDOWN` の末尾で
/// 走る [`notify_tree_select_if_changed`] が、着地した祖先と古い記録の差を**ユーザーの選択
/// 変更**と読んで `ILVN_TREE_SELECTION_CHANGED` を送り、「選択（ナビ）を変えない」はずの
/// glyph クリックでアクティブペインがその祖先へ移動する（実機で確認）。
fn restore_selection_to_node(state: &mut ViewState, node: Option<usize>) {
    let Some(node) = node else {
        return;
    };
    let landing = state
        .model
        .as_deref()
        .and_then(|m| m.as_tree())
        .and_then(|t| t.selection_landing(node));
    match landing {
        Some(landing) => {
            state.selection.select_single(landing.index);
            state.tree.last_selected_node = Some(landing.node);
        }
        // 可視の祖先が 1 つも無い（ルートごと消えた等）。古い index を残すくらいなら捨てる。
        None => {
            state.selection.clear_selection();
            state.tree.last_selected_node = None;
        }
    }
}

/// 項目 `index` の領域だけを `InvalidateRect` して部分再描画する（不可視なら Win32 がクリップ）。
/// アイコン解決反映（List の index キー / Tree の node キー）と hover のフェード（#682）で共用する。
///
/// 幾何は `renderer` の口（[`renderer::item_rect`] → [`renderer::item_extent_rect`]）から採る。
/// **塗る幅・判定する幅・無効化する幅を同じ式に揃えるため**で、ここだけ独自に持つと、帯の側の
/// 見た目が 1 行単位で変わったときに列より右が静かに更新されなくなる（#1933）。
fn invalidate_item(hwnd: HWND, state: &ViewState, index: usize) {
    let Some(invalid) = item_invalid_rect(
        state.mode,
        &state.layouter,
        state.metrics.header_height,
        index,
        state.alternating_fill,
        state.client_width,
    ) else {
        return;
    };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), Some(&invalid), false);
    }
}

/// 選択・フォーカスの変更（#1695）を無効化へ落とす。**表示が変わった項目の矩形だけ**を
/// `InvalidateRect` し、全面へ倒れているときだけクライアント全体を無効化する。
///
/// 項目の矩形へ余裕（`renderer::overlay_bleed`）は足さない。矩形の外へはみ出して描かれるのは
/// 隅バッジ（#887）だけで、**それは描く側の門番 `item_touches` が項目に余裕を足して判定する**
/// ため、隣の項目のバッジはこの矩形に掛かった時点で描き直される。両側で足すと、グリッドでは
/// 1 セルの無効化が周囲 8 セルを巻き込むぶんだけ無駄になる。選択の面・選択枠・フォーカス枠は
/// いずれも行/セル矩形の内側に収まる（`renderer::draw_rows` の `bg`）。
fn invalidate_changes(hwnd: HWND, state: &ViewState, changes: &ItemChanges) {
    match changes {
        ItemChanges::None => {}
        ItemChanges::Items(items) => {
            for &index in items {
                invalidate_item(hwnd, state, index);
            }
        }
        ItemChanges::Full => unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        },
    }
}

/// [`invalidate_item`] が渡す矩形。空（面積 0）になるなら `None`。
///
/// `InvalidateRect` から切り離してあるのは、**空矩形が黙って無視される**ため。幾何を間違えても
/// 症状は「再描画されない」だけで、エラーにもパニックにもならない。ここを純関数にしておけば
/// モードごとの矩形をテストで固定できる。
///
/// **幾何そのものは持たない。** 行かセルかは [`renderer::item_rect`]、幅は
/// [`renderer::item_extent_rect`] が決め、ここが足すのは**列ヘッダー下へのクランプと
/// `Rect` → `RECT` 変換だけ**。塗り（`renderer::draw_rows`）・門番（`renderer::item_touches`）と
/// 同じ式を通るので、交互行色（#1430）の帯のように列より右へ広がるものを敷いても、無効化だけが
/// 列の合計幅で止まることがない（#1933）。
///
/// クランプはモードで分けない。グリッドは列ヘッダーを出さない（`build_grid_metrics` の
/// `header_height` は常に 0）ので `max` は素通りし、仮に出すようになればクランプが要る側になる。
///
/// 受け取るのは**ビューの塗り色 `alternating_fill`**（設定オフとハイコントラストで `None`）で、
/// 帯を敷くモードかどうかの解決は中で [`renderer::view_stripe_color`] に任せる。呼び出し側が
/// 解決した色を受ける形にすると、`view_stripe_color` を通し忘れた呼び出し元が 1 つ増えただけで
/// **グリッドのセルがクライアント幅へ広がる**（1 セルの無効化がそのセル行全部を巻き込む）。
/// `renderer::item_touches` も自分の中で解決しており、判断の置き場所を揃えてある。
fn item_invalid_rect(
    mode: ViewMode,
    layouter: &Layouter,
    header_height: i32,
    index: usize,
    alternating_fill: Option<COLORREF>,
    client_width: i32,
) -> Option<RECT> {
    let rect = renderer::item_extent_rect(
        renderer::view_stripe_color(mode, alternating_fill),
        renderer::item_rect(mode, layouter, index)?,
        client_width,
    );
    // 列ヘッダーの下から始める（ヘッダーの下へ潜り込んだ行は隠れている）。
    let invalid = RECT {
        left: rect.x,
        top: rect.y.max(header_height),
        right: rect.x + rect.width,
        bottom: rect.y + rect.height,
    };
    (invalid.bottom > invalid.top && invalid.right > invalid.left).then_some(invalid)
}

/// hover のフェードに関わっている項目（入場中・退場中）をまとめて部分再描画する（#682）。
fn invalidate_fading(hwnd: HWND, state: &ViewState, keys: [Option<usize>; 2]) {
    for index in keys.into_iter().flatten() {
        invalidate_item(hwnd, state, index);
    }
}

/// hover 対象を `hot` へ移し、フェードを開始（または即時反映）する（#682）。
///
/// 変化が無ければ何もしない。変化したら入場・退場の両方を部分再描画し、フェードするなら
/// コマ送りタイマーを張る。アニメーション無効・ハイコントラストでは 1 コマも回さず終端へ落とす。
fn set_hover_target(hwnd: HWND, state: &mut ViewState, hot: Option<usize>) {
    let before = state.hover.fade.keys();
    if !state.hover.fade.set_target(hot) {
        return;
    }
    if motion::fade_enabled(state.palette.high_contrast) {
        arm_hover_fade(hwnd, state);
    } else {
        state.hover.fade.snap();
        stop_hover_fade(hwnd, state);
    }
    invalidate_fading(hwnd, state, before);
    invalidate_fading(hwnd, state, state.hover.fade.keys());
}

/// フェードのコマ送りタイマーを張る（既に進行中なら何もしない）。
fn arm_hover_fade(hwnd: HWND, state: &mut ViewState) {
    if !state.hover.fade.is_animating() {
        stop_hover_fade(hwnd, state);
        return;
    }
    if state.hover.clock.is_running() {
        return;
    }
    state.hover.clock.start();
    unsafe {
        SetTimer(Some(hwnd), HOVER_FADE_TIMER_ID, motion::TICK_MS, None);
    }
}

/// フェードのコマ送りタイマーを落とす。収束したら必ず通り、CPU を焼き続けないようにする。
fn stop_hover_fade(hwnd: HWND, state: &mut ViewState) {
    if state.hover.clock.is_running() {
        state.hover.clock.stop();
        unsafe {
            let _ = KillTimer(Some(hwnd), HOVER_FADE_TIMER_ID);
        }
    }
}

/// フェードを 1 コマ進める（`WM_TIMER`）。収束したらタイマーを止める。
fn on_hover_fade_tick(hwnd: HWND) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let dt = state.hover.clock.elapsed_ms();
    let keys = state.hover.fade.keys();
    let animating = state.hover.fade.tick(dt);
    invalidate_fading(hwnd, state, keys);
    if !animating {
        stop_hover_fade(hwnd, state);
    }
}

/// カーソルがビューを離れたら `WM_MOUSELEAVE` を受け取れるよう `TrackMouseEvent` を購読する
/// （未購読時のみ）。hover を確実に消すための前提（#731）。
fn ensure_mouse_leave_tracked(hwnd: HWND, state: &mut ViewState) {
    if state.hover.mouse_tracking {
        return;
    }
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
        state.hover.mouse_tracking = true;
    }
}

/// hover 行を `hot` へ更新し、変化した行（旧・新）だけ部分再描画する（#731）。同一なら何もしない。
///
/// 行が変わったらインフォチップ（#896）を畳み、新しい行の上なら表示待ちタイマーを張り直す。
/// 同一行内でマウスが動いただけでは張り直さない（滞留判定が永久にリセットされないように）。
fn apply_hot(hwnd: HWND, state: &mut ViewState, hot: Option<usize>) {
    if hot == state.hover.fade.target() {
        return;
    }
    cancel_info_tip(hwnd, state);
    if hot.is_some() && matches!(state.mode, ViewMode::List | ViewMode::Grid) {
        unsafe {
            SetTimer(Some(hwnd), INFOTIP_TIMER_ID, INFOTIP_DELAY_MS, None);
        }
    }
    set_hover_target(hwnd, state, hot);
}

/// 右ボタンの押下を保留した（右ドラッグ #590 / マウスジェスチャ #1436）まま動かさずに離されたとき、
/// 通常の右クリックとしてコンテキストメニューを出す。キャプチャは呼び出し側が放しておく。
///
/// `grabbed`（押下行）があれば単独選択する。載せる座標は押下点 `start`（スクリーン座標。
/// 理由は `WM_RBUTTONUP` の #1742 の注記）。保留中はキャプチャで `WM_RBUTTONUP` を受けており
/// `DefWindowProc` では出ないので、`WM_CONTEXTMENU` を自分へ送る（既定処理で親へ上がる）。
fn open_context_menu_at_press(hwnd: HWND, start: POINT, grabbed: Option<usize>) {
    if let Some(grabbed) = grabbed {
        if let Some(state) = unsafe { state_mut(hwnd) } {
            state.selection.select_single(grabbed);
            let _ =
                unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false) };
        }
        notify_tree_select_if_changed(hwnd);
    }
    unsafe {
        SendMessageW(
            hwnd,
            WM_CONTEXTMENU,
            Some(WPARAM(hwnd.0 as usize)),
            Some(LPARAM(dnd::pack_point(start.x, start.y))),
        );
    }
}

/// サムネイル（#1435）の到着を待っているインフォチップ。届いたときに同じ内容で出し直すために控える。
struct ShownTip {
    /// チップの項目の安定 ID。
    source_id: usize,
    content: InfoTipContent,
    /// 出したときのアンカー（スクリーン座標）。出し直しでチップが動かないよう同じ点を使う。
    anchor: POINT,
}

/// インフォチップ（#896）を畳み、表示待ち・自動消灯タイマーも止める。
fn cancel_info_tip(hwnd: HWND, state: &mut ViewState) {
    unsafe {
        let _ = KillTimer(Some(hwnd), INFOTIP_TIMER_ID);
        let _ = KillTimer(Some(hwnd), INFOTIP_AUTOPOP_TIMER_ID);
    }
    state.info_tip.hide();
    state.tip_shown = None;
}

/// 表示待ちタイマーの発火。カーソル直下の行を測り直してインフォチップを出す（#896）。
///
/// タイマーを張ってから発火までの間にカーソルがビュー外へ出た／別の行へ移ったケースがあるため、
/// hover 行を信じずここで取り直して突き合わせる。
fn show_info_tip(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), INFOTIP_TIMER_ID);
    }
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    // マウスジェスチャ（#1436）の追跡中は軌跡チップが同じ窓を使っている。追跡中に一覧が
    // 更新されると hover の張り直しで表示待ちが起きうるので、ここで出さない。
    if state.gesture.is_some() {
        return;
    }
    let Some(index) = cursor_hot_index(hwnd, state) else {
        return;
    };
    if Some(index) != state.hover.fade.target() {
        return;
    }
    let Some(roles) = state.model.as_deref().and_then(|m| m.data(index)) else {
        return;
    };
    let Some(content) = info_tip::build_content(&roles) else {
        return;
    };
    let mut anchor = POINT::default();
    if unsafe { GetCursorPos(&mut anchor) }.is_err() {
        return;
    }
    // 画像・動画ならサムネイルを添える（#1435）。手元にあれば最初から絵付きで、無ければ
    // テキストだけで出して親へ生成を頼む（届いたら `apply_tip_thumbnail` が出し直す）。
    let source_id = state.model.as_deref().and_then(|m| m.stable_id(index));
    let (image, request) = match source_id {
        Some(sid) => info_tip::plan_tip_image(
            info_tip::wants_thumbnail(&roles.name, roles.is_dir),
            state.tip_thumbs.get(sid),
        ),
        None => (None, false),
    };
    // ポップアップのオーナーはトップレベルウィンドウでなければならない（このビューは子窓）。
    let owner = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let (palette, dpi) = (state.tip_palette, state.dpi);
    state
        .info_tip
        .show(owner, &content, image, palette, dpi, anchor);
    unsafe {
        SetTimer(
            Some(hwnd),
            INFOTIP_AUTOPOP_TIMER_ID,
            INFOTIP_AUTOPOP_MS,
            None,
        );
    }
    let Some(sid) = source_id.filter(|_| request) else {
        return;
    };
    state.tip_shown = Some(ShownTip {
        source_id: sid,
        content,
        anchor,
    });
    state.pending_tip_thumb = Some((index, sid));
    state.tip_requested.ask(sid);
    // 親は同期で `take_pending_tip_thumbnail` を呼ぶ（`state` の借用はここまでで終わっている）。
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_TIP_THUMBNAIL_WANTED);
}

/// 現在のカーソル位置がビュー内なら直下の行インデックスを、ビュー外なら `None` を返す（#731）。
fn cursor_hot_index(hwnd: HWND, state: &ViewState) -> Option<usize> {
    let mut pt = POINT::default();
    let inside = unsafe {
        if GetCursorPos(&mut pt).is_err() || ScreenToClient(hwnd, &mut pt).0 == 0 {
            false
        } else {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
        }
    };
    inside
        .then(|| state.layouter.hit_test(pt.x, pt.y))
        .flatten()
}

/// マウス移動（`WM_MOUSEMOVE`）で hover 行を追跡する（#731）。カーソルがビューを離れたときに
/// hover を消せるよう、`WM_MOUSELEAVE` を購読しておく。
fn on_hover_move(hwnd: HWND, x: i32, y: i32) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    ensure_mouse_leave_tracked(hwnd, state);
    let hot = state.layouter.hit_test(x, y);
    apply_hot(hwnd, state, hot);
}

/// レイアウタの現在位置をスクロールバーへ反映し、再描画する。
///
/// スクロールはカーソルを動かさないため `WM_MOUSEMOVE` が届かず、放置すると hover 背景が
/// スクロール前の行に取り残される。`sync_scroll_pos` を通る全経路（ホイール／スクロールバー／
/// PageDown・矢印移動の `ensure_visible`／`select_node` 等）で hover をカーソル直下へ追従させる
/// ため、ここで一元的に hit-test し直す。カーソルがビュー外なら hover をクリアする（#731 レビュー）。
fn sync_scroll_pos(hwnd: HWND, state: &mut ViewState) {
    sync_scroll_pos_inner(hwnd, state, None, &ItemChanges::Full);
}

/// スクロールだけが変わった経路（ホイール／スクロールバー／端ホバーの自動スクロール）用（#1661）。
///
/// 既存画素を移動量ぶんずらし、露出した帯だけを無効化する。他に映すものがある経路は
/// [`sync_scroll_pos_changed`] を使う。
fn sync_scroll_pos_scrolled(hwnd: HWND, state: &mut ViewState, prev_offset: i32) {
    sync_scroll_pos_inner(hwnd, state, Some(prev_offset), &ItemChanges::None);
}

/// 選択・フォーカスの変更でスクロールも動いたコマ（#1695）。
///
/// 画素ずらし（#1661）に**変わった項目の無効化**を重ねる。#1661 はこの経路を全面のまま
/// 残していた——`apply_outcome` が変更の再描画を [`sync_scroll_pos`] の全面無効化へ委ねており、
/// 画素ずらしだけに替えると露出した帯の外にある変更（＝移動元の行のハイライト解除）が
/// 映らなくなるためで、`changes` が来るようになった今はその 2 つを重ねればよい。
fn sync_scroll_pos_changed(
    hwnd: HWND,
    state: &mut ViewState,
    prev_offset: i32,
    changes: &ItemChanges,
) {
    sync_scroll_pos_inner(hwnd, state, Some(prev_offset), changes);
}

/// [`sync_scroll_pos`] 系 3 経路の本体。`prev_offset` があれば画素ずらしを試し、ずらせたら
/// `changes` のぶんだけを、ずらせないなら全面を無効化する。
fn sync_scroll_pos_inner(
    hwnd: HWND,
    state: &mut ViewState,
    prev_offset: Option<i32>,
    changes: &ItemChanges,
) {
    let si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_POS,
        nPos: state.layouter.scroll_offset(),
        ..Default::default()
    };
    unsafe {
        SetScrollInfo(hwnd, SB_VERT, &si, true);
    }
    // **画素をずらすのは hover の追従より前**（#1661）。`apply_hot` は変化した項目だけを無効化
    // するが、その矩形は既にスクロール後の座標で採られている。後から `ScrollWindowEx` を呼ぶと
    // 更新領域まで**もう一度**ずらされ、hover の描き直しが 1 スクロールぶん外れた位置に出る。
    //
    // どのみち全面を描き直すコマではずらさない（ずらした画素をそのまま捨てるため）。これは
    // **速さのためだけの分岐**で、判定を誤っても下の全面無効化へ倒れる——「ずらしてよいか」の
    // 門番は `renderer::scroll_shift` 1 か所のままである（#1661）。
    let shifted = !matches!(changes, ItemChanges::Full)
        && prev_offset.is_some_and(|prev| renderer::scroll_pixels(hwnd, state, prev));
    if shifted {
        invalidate_changes(hwnd, state, changes);
    } else {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
    }
    let hot = cursor_hot_index(hwnd, state);
    if hot.is_some() {
        ensure_mouse_leave_tracked(hwnd, state);
    }
    apply_hot(hwnd, state, hot);
}

// ============================================================
// 親への可視範囲通知（ロール解決の pause/resume/update_viewport 起動点）
// ============================================================
//
// いずれの関数も親への `SendMessage` の前に `ViewState` の借用を必ず手放す。親ハンドラーが
// `viewport_range()` / `apply_resolved_icon()` を呼んで子の `ViewState` を再借用しても、
// 二重 `&mut` にならないようにするため。

/// クライアント座標 `(x, y)` が List ヘッダー帯のいずれかの列右端グリップ内なら、その列
/// インデックスを返す（#834）。ヘッダー無し（Tree/Grid）・帯の外・列外は `None`。境界の
/// 左右どちら側からでも掴める（Explorer 相当）。左端の列左境界（x=0）はリサイズ対象にしない。
fn resize_target_at(state: &ViewState, x: i32, y: i32) -> Option<usize> {
    resize_hit(
        &state.metrics.columns,
        state.metrics.header_height,
        state.dpi,
        x,
        y,
    )
}

/// 現在の列定義における `index` 番目の列の安定 ID（#1499）。範囲外は `None`。
///
/// ヒットテストが返す**並び順 index を持ち回らない**ための変換点。index はメニューを開いている
/// 間や通知を跨いだ先で可視カラムが変われば別の列を指す（#1440）。
fn column_id_at(state: &ViewState, index: usize) -> Option<ColumnId> {
    state.metrics.columns.get(index).map(|spec| spec.column)
}

/// [`resize_target_at`] の純粋部分（テスト可能）。列右端グリップ内なら列インデックスを返す。
fn resize_hit(
    columns: &[ColumnSpec],
    header_height: i32,
    dpi: u32,
    x: i32,
    y: i32,
) -> Option<usize> {
    if header_height <= 0 || y < 0 || y >= header_height || columns.is_empty() {
        return None;
    }
    let grip = (COL_RESIZE_GRIP * dpi as i32 / 96).max(1);
    let mut right = 0;
    for (i, spec) in columns.iter().enumerate() {
        right += spec.width;
        if (x - right).abs() <= grip {
            return Some(i);
        }
    }
    None
}

/// device px の列幅を 96dpi 論理 px（config 保存単位）へ戻す（#834）。最小幅でクランプする。
///
/// **ここの下限は列共通の [`COL_MIN_WIDTH`] で、実効の下限（[`col_min_width`]）とは別物**。
/// 保存値が壊れないための床であって、名前列の下限をここで再現はしない——名前列の固定分は
/// DPI 非スケールの `CELL_PADDING` を含むので論理 px へ戻すと 1px 落ちることがあり、それは
/// 復元時に `apply_width_overrides` が device px で拾い直す（#1911）。
fn logical_width(device_width: i32, dpi: u32) -> i32 {
    (device_width * 96 / dpi as i32).max(COL_MIN_WIDTH)
}

/// 列リサイズを開始する（#834）。`col_index` 列の右端グリップを掴んだ `WM_LBUTTONDOWN` で呼ぶ。
/// 開始 x と現在幅を控え、マウスキャプチャを取る。
fn begin_column_resize(hwnd: HWND, col_index: usize, x: i32) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let Some(spec) = state.metrics.columns.get(col_index) else {
            return;
        };
        state.columns.resize = Some(ColResize {
            col_index,
            start_x: x,
            orig_width: spec.width,
        });
    }
    unsafe {
        SetCapture(hwnd);
    }
}

/// 列リサイズ中の `WM_MOUSEMOVE`（#834）。開始幅＋Δを最小幅でクランプして対象列へ反映し再描画する。
fn update_column_resize(hwnd: HWND, x: i32) {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return;
    };
    let Some(resize) = state.columns.resize else {
        return;
    };
    let Some(column) = column_id_at(state, resize.col_index) else {
        return; // 対象列が消えた（列構成の入れ替え）。
    };
    let min_w = col_min_width(column, state.dpi);
    let new_w = (resize.orig_width + (x - resize.start_x)).max(min_w);
    match state.metrics.columns.get_mut(resize.col_index) {
        Some(spec) if spec.width != new_w => spec.width = new_w,
        _ => return, // 対象列消失・幅不変なら再描画不要。
    }
    state.layouter.set_columns(state.metrics.columns.clone());
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
    }
}

/// 列リサイズを確定する（#834）。**変更した 1 列のみ**の現在幅を override（96dpi 論理 px）へ反映し、
/// 同じ 1 列だけを親通知用の pending 列幅マップへ載せ、キャプチャを解放する。未変更列を載せると
/// フォルダー個別値として固定され `resolved_column_widths` の列単位フォールバック（未指定列は
/// グローバル既定へ）が壊れるため、必ずドラッグした列だけを保存する（部分 upsert）。確定したら
/// `true`（呼び出し側が `ILVN_COLUMN_RESIZED` を親へ送る）。リサイズ中でなければ `false`。
fn finish_column_resize(hwnd: HWND) -> bool {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return false;
        };
        let Some(resize) = state.columns.resize.take() else {
            return false;
        };
        if let Some(spec) = state.metrics.columns.get(resize.col_index) {
            let logical = logical_width(spec.width, state.dpi);
            state.columns.widths.insert(spec.column, logical);
            // 場所列（#653）は検索専用で幅を永続化しない。それ以外の列だけ、その 1 列だけを
            // pending に載せる（部分 upsert で未変更列のフォールバックを維持）。
            if spec.column != columns::LOCATION {
                let column = spec.column;
                stage_pending_widths(
                    state,
                    std::collections::BTreeMap::from([(column.as_str().to_string(), logical)]),
                );
            }
        }
    }
    unsafe {
        let _ = ReleaseCapture();
    }
    // 手を離した。ドラッグ中に見送っていた合わせ直し（#1829）をここで張り直す。次の描画を
    // 待たないのは、`WM_LBUTTONUP` の後に無効化が続くとは限らないため（カーソルが動かなければ
    // hover の再描画も来ない）。設定が off なら `arm_if_dirty` が何もしない。
    if let Some(state) = unsafe { state_mut(hwnd) } {
        autofit::arm_if_dirty(hwnd, state);
    }
    true
}

/// 列境界の左右リサイズカーソル（`IDC_SIZEWE`）を出すべきか（#834）。リサイズ中は常に真。
/// それ以外はカーソル現在位置を取り直し（`WM_SETCURSOR` はヒット位置を持たない）、列右端
/// グリップ上なら真。
fn column_resize_cursor_wanted(hwnd: HWND) -> bool {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return false;
    };
    if state.columns.resize.is_some() {
        return true;
    }
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() || ScreenToClient(hwnd, &mut pt).0 == 0 {
            return false;
        }
    }
    resize_target_at(state, pt.x, pt.y).is_some()
}

/// 利用者から見た現在のソート（[`ItemListView::current_sort`] の本体）。
///
/// 基準は「最後にユーザーが要求したソート」。背景ソート（#540 経路B）は完了までモデルの sort
/// 状態を更新しないため、モデルだけを見ると未完了の async 要求中に再クリックしても方向が
/// 切り替わらない（P2）。`requested` を優先し、無ければモデルの現在値を使う。
fn current_sort_of(state: &ViewState) -> SortSpec {
    state.sort.requested.unwrap_or_else(|| {
        state
            .model
            .as_deref()
            .map(|m| m.sort_spec())
            .unwrap_or_default()
    })
}

/// 親ウィンドウへ `WM_NOTIFY` でカスタム通知コードを送る。`ViewState` は触らない。
/// クライアント座標 `(x, y)` が列ヘッダー上なら、クリック列からソート要求を計算して
/// `state.sort.pending` に立て `true` を返す（#540 Phase 2）。同一列（主キー）の再クリックは昇順/降順を
/// トグルし（副キーは保つ）、別列は単一の昇順から始める。List モード（ヘッダー有り）以外・ヘッダー外なら `false`。
fn header_click_to_pending_sort(hwnd: HWND, x: i32, y: i32, ctrl: bool) -> bool {
    let Some(state) = (unsafe { state_mut(hwnd) }) else {
        return false;
    };
    let header_h = state.metrics.header_height;
    // ヘッダーが無い（ツリーモード）か、ヘッダー帯の外なら対象外。
    if header_h <= 0 || y < 0 || y >= header_h {
        return false;
    }
    let Some(col_index) = state.layouter.hit_test_column(x) else {
        return false;
    };
    let Some(spec) = state.metrics.columns.get(col_index) else {
        return false;
    };
    // ソート非対応の列（場所列 #653・状態列 #1105）はヘッダークリックを無視する。
    let Some(role) = columns::sort_role(spec.column) else {
        return false;
    };
    // Ctrl+クリック: 副キーの追加 / 昇降の巡回 / 解除（主キー列なら主の向き反転）。
    // 通常クリック: 主キー列なら向きだけ反転（副キーは保つ）、他の列ならその列の単一昇順（副キー消去）。
    let cur = current_sort_of(state);
    let (cur_role, cur_desc) = cur.primary();
    let spec = if ctrl {
        cur.toggled_secondary(role)
    } else if role == cur_role {
        cur.with_primary_descending(!cur_desc)
    } else {
        SortSpec::single(role, false)
    };
    state.sort.pending = Some(spec);
    // 次回のトグル基準として要求済みソートを記録する（async 完了前でも正しくトグルさせる）。
    state.sort.requested = Some(spec);
    true
}

/// その項目を copy/move の**転送元にできない**か（#656）。
///
/// - 実体（バイトストリーム）を持たない合成コンテナ（クラウドセクションのサービスルート・
///   SharePoint サイトノード・OneDrive プレースホルダー）
/// - ドライブルート（`C:\` 等。Explorer 同様コピー/移動不可）
///
/// `WM_LBUTTONDOWN` のドラッグ開始判定と、ピン行を OLE ドラッグに載せない判定（#1899）が
/// 共有する。**この 2 つは同じ条件でなければならない**——ずれると「掴めるのに `CF_HDROP` に
/// 載り、別ボリュームへ落とすとドライブ丸ごとコピーになる」行が生まれる。
fn undraggable_source(path: &std::path::Path) -> bool {
    crate::presentation::utils::is_synthetic_container_path(&path.to_string_lossy())
        || (path.is_absolute() && path.parent().is_none())
}

/// ドラッグ開始をここで打ち切るか（#656 / #1899）。
///
/// 転送元にできない項目は掴ませない。ただし**ピン留めセクションの行は例外**——あちらで掴むのは
/// 登録レコードであって参照先の実体ではないので、`C:\` やクラウドサービスのルートをピン留めして
/// いると「ピンにはできるのに並べ替えだけできない」行が残る。
fn blocks_drag_start(path: &std::path::Path, pinned_row: bool) -> bool {
    !pinned_row && undraggable_source(path)
}

/// そのドラッグを OLE（`CF_HDROP` / 仮想 `IDataObject`）に載せず、手動内部 D&D へ直行させるか
/// （#1899）。
///
/// [`blocks_drag_start`] で例外にしたピン行がこれに当たる。載せてしまうと、ドライブルートの
/// ピンが「`C:\` のドラッグ」として外へ出ていき、別ボリュームへ落とせばドライブ丸ごとの
/// コピーになる。手動内部 D&D なら、宛先の解決が並べ替えか既存の門番（ルートは #1164 /
/// 合成コンテナはソースが組めない）のどちらかに閉じる。
fn record_only_drag(path: &std::path::Path, pinned_row: bool) -> bool {
    pinned_row && undraggable_source(path)
}

fn notify_parent(hwnd: HWND, ctrl_id: i32, code: u32) -> LRESULT {
    let parent = match unsafe { GetParent(hwnd) } {
        Ok(p) => p,
        Err(_) => return LRESULT(0),
    };
    let mut nmhdr = NMHDR {
        hwndFrom: hwnd,
        idFrom: ctrl_id as usize,
        code,
    };
    unsafe {
        SendMessageW(
            parent,
            WM_NOTIFY,
            Some(WPARAM(ctrl_id as usize)),
            Some(LPARAM(&mut nmhdr as *mut _ as isize)),
        )
    }
}

/// 子ウィンドウ ID（親への `WM_NOTIFY` の `idFrom`）。ネイティブコントロールの `GetDlgCtrlID`
/// と同じく、`close_tab` のペイン再採番（`SetWindowLongPtrW(GWLP_ID)`）にも追従するよう毎回読む。
fn ctrl_id_of(hwnd: HWND) -> i32 {
    unsafe { GetDlgCtrlID(hwnd) }
}

/// スクロール操作時に呼ぶ。初回は `ILVN_SCROLL_BEGIN`、毎回タイマー再設定＋`ILVN_VIEWPORT_CHANGED`。
fn on_scroll_activity(hwnd: HWND) {
    let begin = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        let begin = !state.scrolling;
        state.scrolling = true;
        begin
    };
    // 借用を手放してから副作用（タイマー設定・親通知）を行う。
    unsafe {
        SetTimer(Some(hwnd), SCROLL_END_TIMER_ID, SCROLL_END_DELAY_MS, None);
    }
    let ctrl_id = ctrl_id_of(hwnd);
    if begin {
        notify_parent(hwnd, ctrl_id, ILVN_SCROLL_BEGIN);
    }
    notify_parent(hwnd, ctrl_id, ILVN_VIEWPORT_CHANGED);
}

/// スクロール停止タイマー発火時に呼ぶ。`ILVN_SCROLL_END` を送る。
fn on_scroll_end(hwnd: HWND) {
    let _ = unsafe { KillTimer(Some(hwnd), SCROLL_END_TIMER_ID) };
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if !state.scrolling {
            return;
        }
        state.scrolling = false;
    }
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_SCROLL_END);
}

/// 可視範囲が変わったこと（リサイズ等のスクロール外要因）を親へ通知する。
fn notify_viewport_changed(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_VIEWPORT_CHANGED);
}

/// フォーカス獲得（`WM_SETFOCUS`）を親へ通知する。
fn notify_focus_gained(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_GOT_FOCUS);
}

/// フォーカス行の活性化（List / Grid のダブルクリック、または全モードの Enter）を親へ通知する。
fn notify_activated(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_ITEM_ACTIVATED);
}

/// Backspace 押下を親へ通知する。
fn notify_backspace(hwnd: HWND) {
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_BACKSPACE);
}

/// ツリーモードで選択ノードがユーザー操作により変わったとき、親へ `ILVN_TREE_SELECTION_CHANGED`
/// を送る。`last_selected_node` との差分検出で重複通知を避ける。`ViewState` の借用を必ず手放して
/// から `notify_parent` する（親ハンドラーが `selected_node` 等で再借用するため）。
fn notify_tree_select_if_changed(hwnd: HWND) {
    let changed = {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if state.mode != ViewMode::Tree {
            return;
        }
        let current_node = state.selection.current().and_then(|i| {
            state
                .model
                .as_deref()
                .and_then(|m| m.as_tree())
                .and_then(|t| t.node_at_visible(i))
        });
        if current_node.is_some() && current_node != state.tree.last_selected_node {
            state.tree.last_selected_node = current_node;
            true
        } else {
            false
        }
    };
    if changed {
        notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_TREE_SELECTION_CHANGED);
    }
}

/// キーによる行移動の後処理（`WM_KEYDOWN` / `ILVM_NAV_EDGE` 共通）。`ViewState` の借用を
/// 手放した後で呼ぶこと（各 `notify_*` が再借用するため）。
fn notify_after_key_nav(hwnd: HWND) {
    // ツリー展開要求（遅延 populate）を親へ通知する。
    notify_expand_if_pending(hwnd);
    // 展開/折りたたみ状態が変わったらツリー監視の再追従を親へ通知する (#537)。
    notify_tree_expansion_changed_if_pending(hwnd);
    // 矢印キーでの選択ノード移動を親へ通知（ナビゲーション駆動）。
    notify_tree_select_if_changed(hwnd);
    // 矢印・PageUp/Down 等でスクロールし可視範囲が変わり得るため通知。
    notify_viewport_changed(hwnd);
}

/// `pending_expand` が立っていれば親へ `ILVN_EXPAND_NEEDED` を送る。`ViewState` の借用を
/// 必ず手放してから呼ぶこと（親ハンドラーが `take_pending_expand` / `set_children` で再借用するため）。
fn notify_expand_if_pending(hwnd: HWND) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if state.tree.pending_expand.is_none() {
            return;
        }
    }
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_EXPAND_NEEDED);
}

/// `pending_expansion_changed` が立っていれば親へ `ILVN_TREE_EXPANSION_CHANGED` を送る (#537)。
/// `ViewState` の借用を必ず手放してから呼ぶこと（親ハンドラーが reconcile で再借用するため）。
fn notify_tree_expansion_changed_if_pending(hwnd: HWND) {
    {
        let Some(state) = (unsafe { state_mut(hwnd) }) else {
            return;
        };
        if !state.tree.pending_expansion_changed {
            return;
        }
        state.tree.pending_expansion_changed = false;
    }
    notify_parent(hwnd, ctrl_id_of(hwnd), ILVN_TREE_EXPANSION_CHANGED);
}

/// 削除でフォーカス行が消えたとき、選択を移す隣接表示 index を返す (#546)。`old_pos` は
/// 削除された行の表示位置、`count` は削除後の件数。削除位置に繰り上がった行（同じ index）を
/// 選び、末尾削除では直前の行へ寄せる。空リストなら `None`。
fn removal_focus_neighbor(old_pos: usize, count: usize) -> Option<usize> {
    (count > 0).then(|| old_pos.min(count - 1))
}

#[cfg(test)]
impl ItemListView {
    /// 交互行色（#1430）でこのビューが敷く帯の色。`None` は敷かない。
    ///
    /// **配る口を持たない設計の検査点。** 値は `Theme` が運び、`new` と `apply_theme` の
    /// 2 か所で取り込む。そのどちらが欠けても実機では静かに壊れる（新しいタブだけ帯が
    /// 出ない／設定を変えても再起動まで変わらない）ので、読み出しだけ試験用に開ける。
    fn alternating_fill_for_test(&self) -> Option<COLORREF> {
        unsafe { state_mut(self.handle) }.and_then(|s| s.alternating_fill)
    }

    /// 常時オートフィット（#1829）の合わせ直しの印が立っているか。
    ///
    /// **印を立てる 3 か所を個別に守るための検査点。** 内容の変化は
    /// `always_autofit_widens_the_name_column_and_never_persists_it` が入口から幅で見られるが、
    /// ヘッダーラベルの作り直し（ロケール切替）と非同期セルの着地（#1105）は、幅が動くとは
    /// 限らない（同じラベル・短い状態文字列）ので外から見えない。印の有無なら、公開 API を
    /// 叩いた結果として観測できる。
    fn autofit_dirty_for_test(&self) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.columns.autofit_dirty)
    }

    /// 印を落とす（試験用）。「この操作で初めて立った」ことを言うための下ごしらえ。
    fn clear_autofit_dirty_for_test(&self) {
        if let Some(state) = unsafe { state_mut(self.handle) } {
            state.columns.autofit_dirty = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2238: 支援技術の選択要求を断るのは、複数選択できないモード（ツリー）だけ。
    ///
    /// MSAA / UIA の入口はモードを自分で見ず [`ViewMode::accepts_accessible_select`] を呼ぶ。
    /// ここでモードの分岐が崩れると（一覧でも断る／ツリーでも素通す）、両方の入口がそろって
    /// 公開した契約（`MULTISELECTABLE` / `CanSelectMultiple`）から外れる。
    #[test]
    fn accessible_select_is_refused_only_where_selection_is_single() {
        let mut sel = SelectionManager::new();
        sel.set_count(10);
        sel.select_single(2);
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert!(mode.selects_multiple(), "{mode:?}");
            for req in [
                AccessibleSelect::Add,
                AccessibleSelect::Extend,
                AccessibleSelect::ExtendAdd,
            ] {
                assert!(
                    mode.accepts_accessible_select(&sel, 5, req),
                    "{mode:?} {req:?}"
                );
            }
        }
        assert!(!ViewMode::Tree.selects_multiple());
        for req in [
            AccessibleSelect::Add,
            AccessibleSelect::Extend,
            AccessibleSelect::ExtendAdd,
        ] {
            assert!(
                !ViewMode::Tree.accepts_accessible_select(&sel, 5, req),
                "{req:?}"
            );
        }
        assert!(ViewMode::Tree.accepts_accessible_select(&sel, 5, AccessibleSelect::Take));
    }

    /// #2294: スクロールマーカーの色トークンが `Palette` へ写っていること。
    #[test]
    fn palette_carries_search_marker_fill_from_tokens() {
        let tokens = ColorTokens::default();
        let palette = Palette::from_tokens(&tokens);
        assert_eq!(palette.search_marker_fill, tokens.search_marker_fill);
    }

    /// #1430: 帯の色を `Theme` から取り込む 2 経路（生成・テーマ再適用）が両方とも生きている。
    ///
    /// この機能は #1429 の `set_inactive_dim` のような「配る口」を持たず、`ItemListView::new` と
    /// `apply_theme` が**どちらも `&Theme` から取る**ことだけで全経路を覆う設計にしてある。
    /// 裏返すと、片方の代入が消えてもコンパイルは通り、他のテストも緑のままになる:
    ///
    /// - `new` 側が消える → **新しく作ったタブだけ帯が出ない**（#1429 が
    ///   `PaneManager::apply_inactive_dim` の doc で認めている穴と同じ形）
    /// - `apply_theme` 側が消える → **設定で切り替えても再起動するまで変わらない**
    ///
    /// どちらも「設計の主張」そのものなので、ここで両方を潰しておく。
    #[test]
    fn the_stripe_color_is_taken_from_the_theme_at_creation_and_on_reapply() {
        use crate::domain::config::ThemeConfig;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let theme_with = |on: bool| {
            Theme::new(&Some(ThemeConfig {
                alternating_rows: on,
                // 実機のテーマ解決（`ThemeMode::System`）に依存しないよう色を固定する。
                // ハイコントラストの開発機では `alternating_row_fill` が `None` を返すので、
                // その場合はこのテスト自体を飛ばす（下の early return）。
                alternating_row_light: Some("#123456".into()),
                alternating_row_dark: Some("#123456".into()),
                ..Default::default()
            }))
        };

        let on = theme_with(true);
        let Some(expected) = on.alternating_row_fill() else {
            // ハイコントラスト表示中の開発機。敷かないのが正しい挙動で、それは
            // `high_contrast_never_stripes_even_when_a_color_is_pinned` が別に固定している。
            return;
        };

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let view = ItemListView::new(host, 1, &on).expect("一覧ビューを作れない");
        assert_eq!(
            view.alternating_fill_for_test(),
            Some(expected),
            "生成時に `Theme` から取り込んでいない（新しいタブだけ帯が出ない）"
        );

        view.apply_theme(&theme_with(false));
        assert_eq!(
            view.alternating_fill_for_test(),
            None,
            "テーマ再適用でオフを取り込んでいない（設定で切っても消えない）"
        );

        view.apply_theme(&on);
        assert_eq!(
            view.alternating_fill_for_test(),
            Some(expected),
            "テーマ再適用でオンを取り込んでいない（設定で入れても再起動まで出ない）"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// `WM_SIZE` はクライアント全面を無効化する（#1967）。
    ///
    /// **`Layouter` 側のテストではこれを守れない。** `set_viewport_height` が
    /// `clamp_scroll` でスクロール位置を動かすことは「なぜ無効化が要るか」の前提でしか
    /// なく、`WM_SIZE` の腕から `InvalidateRect` を落としても緑のまま通る。守るには
    /// 実ウィンドウへメッセージを送って更新領域を読むしかないので、
    /// `the_stripe_color_is_taken_from_the_theme_at_creation_and_on_reapply` と同じ形で
    /// `WS_POPUP` のホストを立てる。
    ///
    /// 落ちたときの症状は #1967 そのもの——クラススタイルは `CS_DBLCLKS` のみ、親の
    /// 配置は `DeferWindowPos` で露出した帯しか無効化しないので、拡大前のクライアント
    /// 矩形ぶんの画素が「丸められる前のスクロール位置・狭かった頃の名前列」のまま残る。
    #[test]
    fn resizing_invalidates_the_whole_client_area() {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{GetUpdateRect, ValidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, WINDOW_EX_STYLE, WS_CLIPCHILDREN,
            WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                // **可視でなければ測れない。** 非表示のウィンドウは更新領域を溜めないので
                // （`InvalidateRect` を直に呼んでも `GetUpdateRect` は空を返す、実測）、
                // `WS_VISIBLE` を付けたうえで全モニターの外へ置く。
                WS_POPUP | WS_CLIPCHILDREN | WS_VISIBLE,
                -30000,
                -30000,
                // ビューは 800x600 で作られる。ホストを小さくすると更新領域が親の
                // 可視領域で切られ、「全面が汚れたか」を測れなくなる。
                1000,
                800,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        // 生成時の無効化を捨てて更新領域を空にする。ここが空でないと、`WM_SIZE` が
        // 何もしなくても「汚れている」と読めてしまう。
        unsafe {
            let _ = ValidateRect(Some(view.handle), None);
        }
        let mut before = RECT::default();
        let dirty_before =
            unsafe { GetUpdateRect(view.handle, Some(&mut before), false) }.as_bool();
        // 幅・高さは lparam から読まれる（実際の窓は広げない）。無効化されるのは
        // `InvalidateRect(.., None, ..)` なのでクライアント全面。
        let lparam = LPARAM(((300i32 << 16) | 500i32) as isize);
        unsafe {
            SendMessageW(view.handle, WM_SIZE, Some(WPARAM(0)), Some(lparam));
        }

        let mut update = RECT::default();
        let dirty = unsafe { GetUpdateRect(view.handle, Some(&mut update), false) }.as_bool();
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(view.handle, &mut client);
            let _ = DestroyWindow(host);
        }

        assert!(
            !dirty_before,
            "前提が崩れている: 更新領域を空にできていない"
        );
        assert!(
            dirty,
            "`WM_SIZE` が再描画を要求していない（拡大前のクライアント矩形ぶんの画素が残る、#1967）"
        );
        assert_eq!(
            (update.left, update.top, update.right, update.bottom),
            (client.left, client.top, client.right, client.bottom),
            "更新領域がクライアント全面でない（保持された画素の一部が残る、#1967）"
        );
    }

    /// `svg_icon_cache` のキーが `(res_id, tint)` の対であること（#1771）。
    ///
    /// res_id だけをキーにすると、色違いを焼いたとき 2 色目が 1 色目のキャッシュを引いて
    /// 別タグが同じ絵になる——これがこの Issue の核心の失敗モード。
    #[test]
    fn svg_icon_cache_is_keyed_by_tint() {
        use crate::presentation::icon_helper::TAG_SECTION_SVG_RES_ID;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        let plain = view.custom_icon_from_svg(TAG_SECTION_SVG_RES_ID, None);
        let red = view.custom_icon_from_svg(TAG_SECTION_SVG_RES_ID, Some(0x00B3_261E));
        let blue = view.custom_icon_from_svg(TAG_SECTION_SVG_RES_ID, Some(0x001A_5FB4));
        let red2 = view.custom_icon_from_svg(TAG_SECTION_SVG_RES_ID, Some(0x00B3_261E));

        assert!(
            plain >= 0,
            "SVG リソースを焼けていない（テストバイナリにリソースが入っていないと全部 -1 で一致し、このテストが無内容になる）"
        );
        assert_ne!(
            red, blue,
            "色違いが同じ iIcon を引いている＝キャッシュキーに色が入っていない"
        );
        assert_ne!(red, plain);
        assert_eq!(red2, red, "同じ色は再ラスタライズせずキャッシュを返すこと");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 永続キャッシュ（#1415）から復元したセルは `stale` で載り、その後にその場で測った値が
    /// 同じセルへ届くと `stale` が落ちる（薄い表示が消える）。実ビューの `cell_overrides` で見る
    /// ——モックは実測とキャッシュを別ハンドルに分けて控えるだけなので、「上書きで印が落ちる」は
    /// ここでしか縛れない。
    #[test]
    fn fresh_measurement_replaces_stale_display() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let cell = |view: &ItemListView| {
            unsafe { state_mut(view.handle) }
                .and_then(|s| s.cell_overrides.get(&(3, columns::SIZE)).cloned())
        };

        view.apply_cached_cell_text(3, columns::SIZE, "≈12,345".to_string());
        let cached = cell(&view);

        view.apply_resolved_cell_text(3, columns::SIZE, "12,400".to_string());
        let fresh = cell(&view);

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(
            cached,
            Some(CellOverride {
                text: "≈12,345".to_string(),
                stale: true,
            }),
            "キャッシュ由来の値は stale で載るべき"
        );
        assert_eq!(
            fresh,
            Some(CellOverride {
                text: "12,400".to_string(),
                stale: false,
            }),
            "その場で測った値が届いたら stale は落ちるべき"
        );
    }

    /// ソートコマンド（#1480）が記録した要求が、実ビューのヘッダーの昇降トグルの基準になる。
    ///
    /// 背景ソート（#540 経路B）の完了前はモデルが古い並びのままなので、モデルの「名前・昇順」を
    /// 基準にすると、要求済みの「名前・降順」から名前列を押しても降順のまま（トグルしない）。
    /// 記録はモデルより優先され、新しい一覧（`set_model`）で既定へ戻る。モックでは測れない
    /// （モックは `current_sort` を自前で書き直している）ので実ビューで固定する。
    #[test]
    fn requested_sort_is_the_header_toggle_base_until_a_new_listing() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let listing = || {
            FileItemModel::new(vec![FileItem::new(
                "a.txt".to_string(),
                PathBuf::from(r"C:\a.txt"),
                FileType::File,
                0,
                None,
                0,
            )])
        };
        view.set_model(Box::new(listing()));

        view.note_requested_sort(SortSpec::single(SortRole::Name, true));
        let recorded = view.current_sort();
        let model = view.model_sort();
        // 名前列（左端）のヘッダーを押す。トグル基準は記録した「名前・降順」。
        let name_x = unsafe { state_mut(view.handle) }
            .map(|s| {
                let index = s
                    .metrics
                    .columns
                    .iter()
                    .position(|c| c.column == columns::NAME)
                    .expect("名前列");
                (0..600)
                    .find(|x| s.layouter.hit_test_column(*x) == Some(index))
                    .expect("名前列のヘッダー位置")
            })
            .expect("view state");
        let header_hit = header_click_to_pending_sort(view.handle, name_x, 1, false);
        let toggled = view.take_pending_sort();

        view.set_model(Box::new(listing()));
        let after_new_listing = view.current_sort();

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(
            recorded,
            SortSpec::single(SortRole::Name, true),
            "記録はモデルより優先"
        );
        assert_eq!(
            model,
            Some(SortSpec::single(SortRole::Name, false)),
            "モデルは未変更（前提）"
        );
        assert!(header_hit, "名前列のヘッダーを押せている（前提）");
        assert_eq!(
            toggled,
            Some(SortSpec::single(SortRole::Name, false)),
            "要求済みの降順から昇順へトグルする"
        );
        assert_eq!(
            after_new_listing,
            SortSpec::single(SortRole::Name, false),
            "新しい一覧では記録を捨てて既定へ戻る"
        );
    }

    /// `current` を要求済みソートとして記録した実ビューで、`column` のヘッダーをクリック（`ctrl` が
    /// 真なら Ctrl+クリック）し、
    /// 確定した保留中のソート要求を返す（ヘッダーに当たらなければ `None`）。
    fn header_click_result(
        current: SortSpec,
        column: columns::ColumnId,
        ctrl: bool,
    ) -> Option<SortSpec> {
        header_click_result_with_columns(current, column, ctrl, None)
    }

    /// [`header_click_result`] の可視列指定版。既定で出ない列（メタデータ列, #1385）のヘッダーを
    /// 押すときは、先に可視集合へ入れておく。
    fn header_click_result_with_columns(
        current: SortSpec,
        column: columns::ColumnId,
        ctrl: bool,
        visible: Option<Vec<columns::ColumnId>>,
    ) -> Option<SortSpec> {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        // 列の自動非表示（#1422、既定オン）を切っておく。ビューの幅が狭いと優先度の低い列
        // （種類など）が隠れ、押したい列のヘッダーがそもそも無くなる（#2381 と #2382 の
        // 同時マージで main が赤になった原因）。
        let _auto_hide = auto_hide::AutoHideGuard::set(false);
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1200,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        view.set_model(Box::new(FileItemModel::new(vec![FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\a.txt"),
            FileType::File,
            0,
            None,
            0,
        )])));
        if visible.is_some() {
            view.set_visible_columns(visible);
        }
        view.note_requested_sort(current);
        let x = unsafe { state_mut(view.handle) }
            .map(|s| {
                let index = s
                    .metrics
                    .columns
                    .iter()
                    .position(|c| c.column == column)
                    .expect("対象の列");
                (0..1200)
                    .find(|x| s.layouter.hit_test_column(*x) == Some(index))
                    .expect("列のヘッダー位置")
            })
            .expect("view state");
        let hit = header_click_to_pending_sort(view.handle, x, 1, ctrl);
        let pending = view.take_pending_sort();
        let recorded = view.current_sort();
        unsafe {
            let _ = DestroyWindow(host);
        }
        assert!(hit, "ヘッダーを押せている（前提）");
        assert_eq!(
            pending,
            Some(recorded),
            "要求は次のトグル基準へも記録される"
        );
        pending
    }

    /// Ctrl+他の列は副キーとして昇順で追加し、主キーは変えない。
    #[test]
    fn ctrl_header_click_appends_secondary_key() {
        let current = SortSpec::single(SortRole::Type, true);
        let pending = header_click_result(current, columns::SIZE, true);
        assert_eq!(
            pending.map(|p| (p.primary(), p.secondary().to_vec())),
            Some(((SortRole::Type, true), vec![(SortRole::Size, false)])),
            "主キーは不変、副キーとしてサイズ昇順が足される"
        );
    }

    /// Ctrl+副キー列は 昇順→降順→解除 と巡回する。
    #[test]
    fn ctrl_header_click_on_secondary_cycles_and_removes() {
        let asc = SortSpec::single(SortRole::Type, false).toggled_secondary(SortRole::Size);
        let desc = header_click_result(asc, columns::SIZE, true).expect("要求");
        assert_eq!(desc.secondary(), &[(SortRole::Size, true)]);
        let removed = header_click_result(desc, columns::SIZE, true).expect("要求");
        assert_eq!(removed, SortSpec::single(SortRole::Type, false));
    }

    /// Ctrl+主キー列は主の昇降だけを反転し、副キーを保つ。
    #[test]
    fn ctrl_header_click_on_primary_flips_keeping_secondaries() {
        let current = SortSpec::single(SortRole::Type, false).toggled_secondary(SortRole::Size);
        let pending = header_click_result(current, columns::TYPE, true).expect("要求");
        assert_eq!(pending, current.with_primary_descending(true));
        assert_eq!(pending.secondary(), &[(SortRole::Size, false)]);
    }

    /// メタデータ列（#1385）のヘッダーを押すと、その列のメタデータロールの昇順が要求され（通常
    /// クリック）、Ctrl+クリックでは副キーとして加わる。`request_sort` へ届くのは `sort_role` が
    /// `Some` の列だけなので、列の定義が `None` に戻ると押しても何も起きなくなる。
    #[test]
    fn metadata_column_header_click_requests_the_metadata_sort() {
        use crate::domain::item_metadata::MetadataField;
        let title = SortRole::Metadata(MetadataField::Title);
        let visible = || Some(vec![columns::NAME, columns::TITLE]);

        let plain = header_click_result_with_columns(
            SortSpec::single(SortRole::Name, false),
            columns::TITLE,
            false,
            visible(),
        );
        assert_eq!(plain, Some(SortSpec::single(title, false)));

        let ctrl = header_click_result_with_columns(
            SortSpec::single(SortRole::Name, false),
            columns::TITLE,
            true,
            visible(),
        );
        assert_eq!(
            ctrl.map(|p| (p.primary(), p.secondary().to_vec())),
            Some(((SortRole::Name, false), vec![(title, false)])),
            "Ctrl+クリックは副キーとして加わる"
        );
    }

    /// 主キー列の通常クリックは主の昇降だけを反転し、副キーを保つ。
    #[test]
    fn plain_header_click_on_primary_keeps_secondaries() {
        let current =
            SortSpec::single(SortRole::Type, false).toggled_secondary(SortRole::ModifiedTime);
        let pending = header_click_result(current, columns::TYPE, false);
        assert_eq!(
            pending,
            Some(current.with_primary_descending(true)),
            "副キー（更新日時・昇順）を保ったまま主キーが降順になる"
        );
        assert_eq!(pending.map(|p| p.secondary().len()), Some(1));
    }

    /// 主キーでない列の通常クリックは、その列の単一昇順になる（副キーは消える）。
    #[test]
    fn plain_header_click_on_other_column_clears_secondaries() {
        let current =
            SortSpec::single(SortRole::Type, true).toggled_secondary(SortRole::ModifiedTime);
        let pending = header_click_result(current, columns::SIZE, false);
        assert_eq!(pending, Some(SortSpec::single(SortRole::Size, false)));
    }

    /// メタデータのグループ化（#2570）で、走査結果が見出しだけを変えたとき（行の並びは同じ）は
    /// 編集中のインラインリネームを畳まない。行が動いたときは従来どおり畳む。
    ///
    /// 落ちる条件: 見出しだけの変化を「行が動いた」として扱う——走査待ちの間に始めた改名の入力が
    /// 黙って捨てられる（PR#2576 レビュー P2）。
    #[test]
    fn metadata_regroup_without_row_moves_keeps_the_inline_rename() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::item_metadata::{ItemMetadata, MetadataField};
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
        use std::sync::Arc;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let file = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!(r"C:\{name}")),
                FileType::File,
                1,
                None,
                0,
            )
        };
        let model = FileItemModel::new(vec![file("a.txt"), file("b.txt")]);
        let a = model.source_id_of("a.txt").expect("a.txt");
        let b = model.source_id_of("b.txt").expect("b.txt");
        view.set_model(Box::new(model));
        view.set_group_role(Some(SortRole::Metadata(MetadataField::Artist)));
        let artist = |name: &str| {
            Some(Arc::new(ItemMetadata {
                artists: vec![name.to_string()],
                ..Default::default()
            }))
        };
        let editing = |view: &ItemListView| {
            unsafe { state_mut(view.handle) }.is_some_and(|s| inline_edit::is_editing(s))
        };

        let began = view.begin_inline_rename(0, None);
        let before = editing(&view);
        // 全件が「値なし」→「Bob」。並び（a, b）は同じで見出しだけが変わる。
        let layout_only = view.apply_item_metadata(&[(a, artist("Bob")), (b, artist("Bob"))]);
        let after_layout = editing(&view);
        // b を「Alice」にすると b が前のグループへ移り、行が動く。
        let rows_moved = view.apply_item_metadata(&[(b, artist("Alice"))]);
        let after_rows = editing(&view);

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(began && before, "前提: 改名の編集が始まっている");
        assert!(!layout_only, "見出しだけの変化は「行が動いた」ではない");
        assert!(after_layout, "見出しだけの変化では改名を畳まない");
        assert!(rows_moved, "行が動いたら true");
        assert!(!after_rows, "行が動いたら改名を畳む");
    }

    /// メタデータ条件の即時フィルターで、走査完了により現れた行のマークが失われない（#2572）。
    /// `apply_view_change` が「変更前に不可視だった backup 側のチェック」を再マップへ足さないと、
    /// 現れた a・c が未チェックのままになり、フィルター解除の合流からも落ちて全件チェックに戻らない。
    #[test]
    fn metadata_filter_reveal_keeps_marks() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::item_metadata::ItemMetadata;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let file = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!(r"C:\{name}")),
                FileType::File,
                1,
                None,
                0,
            )
        };
        let model = FileItemModel::new(vec![file("a.jpg"), file("b.jpg"), file("c.jpg")]);
        let a = model.source_id_of("a.jpg").expect("a");
        let b = model.source_id_of("b.jpg").expect("b");
        let c = model.source_id_of("c.jpg").expect("c");
        view.set_model(Box::new(model));
        let width = |w: u32| {
            Some(std::sync::Arc::new(ItemMetadata {
                width: Some(w),
                ..Default::default()
            }))
        };
        // フィルターの無い状態で全件をチェックしておく。
        {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            for i in 0..3 {
                state.selection.set_checked(i, true);
            }
        }
        let checked_ids = |view: &ItemListView| -> Vec<usize> {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            let m = state.model.as_deref().expect("モデル");
            let mut ids: Vec<usize> = state
                .selection
                .checked_indices()
                .into_iter()
                .filter_map(|i| m.stable_id(i))
                .collect();
            ids.sort_unstable();
            ids
        };

        // 全件未走査 → 条件に合う行が無く、全件が隠れる。
        view.set_filter(Some("width:>100"));
        let hidden_all = checked_ids(&view);
        // 走査完了: a(200)・c(300) が現れる。現れた行はチェック済みでなければならない。
        view.apply_item_metadata(&[(a, width(200)), (b, width(50)), (c, width(300))]);
        let revealed = checked_ids(&view);
        // 解除すると、隠れていた b も含めて全件がチェック済みに戻る。
        view.set_filter(None);
        let restored = checked_ids(&view);

        unsafe {
            let _ = DestroyWindow(host);
        }

        let mut ac = vec![a, c];
        ac.sort_unstable();
        let mut abc = vec![a, b, c];
        abc.sort_unstable();
        assert!(hidden_all.is_empty(), "前提: 全件が隠れている");
        assert_eq!(revealed, ac, "現れた行のチェックが失われた");
        assert_eq!(restored, abc, "解除後に全件のチェックへ戻らない");
    }

    /// 背景 stat（#2327）で陳腐化が分かった行だけ、キャッシュ由来（stale）の上書きと比較キーを
    /// 外す。その場で測った（fresh）行には触らない。
    #[test]
    fn discard_cached_sizes_keeps_a_fresh_measurement() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        let model = FileItemModel::new(vec![
            FileItem::new(
                "adir".to_string(),
                PathBuf::from(r"C:\adir"),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "bdir".to_string(),
                PathBuf::from(r"C:\bdir"),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ]);
        let stale_id = model.source_id_of("adir").expect("adir があるはず");
        let fresh_id = model.source_id_of("bdir").expect("bdir があるはず");
        view.set_model(Box::new(model));
        view.set_sort(SortSpec::single(SortRole::Size, false));

        // adir はキャッシュ由来（薄い表示）、bdir はその場で測った値。両方に比較キーを載せる。
        view.apply_cached_cell_text(stale_id, columns::SIZE, "≈900".to_string());
        view.apply_measured_sizes(&[(stale_id, 900)]);
        view.apply_resolved_cell_text(fresh_id, columns::SIZE, "300".to_string());
        view.apply_measured_sizes(&[(fresh_id, 300)]);

        // 比較キーが効いて bdir（300）が adir（900）より前へ来ている。
        assert_eq!(
            view.stable_id(0),
            Some(fresh_id),
            "計算値どおり bdir が先に来ているはず"
        );
        assert_eq!(view.stable_id(1), Some(stale_id));

        view.discard_cached_sizes(&[stale_id, fresh_id]);

        let overrides = |view: &ItemListView, id: usize| {
            unsafe { state_mut(view.handle) }
                .and_then(|s| s.cell_overrides.get(&(id, columns::SIZE)).cloned())
        };
        let stale_override = overrides(&view, stale_id);
        let fresh_override = overrides(&view, fresh_id);
        // 比較キーを外すと adir は再び 0 バイト扱いに戻り、bdir（300）より前へ来る。
        let first = view.stable_id(0);
        let second = view.stable_id(1);

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(stale_override, None, "キャッシュ由来の上書きは外れるはず");
        assert_eq!(
            fresh_override,
            Some(CellOverride {
                text: "300".to_string(),
                stale: false,
            }),
            "その場で測った上書きは残るはず"
        );
        assert_eq!(
            first,
            Some(stale_id),
            "比較キーが外れた adir が 0 バイト扱いで先頭へ戻るはず"
        );
        assert_eq!(second, Some(fresh_id));
    }

    /// 走査を本体だけに絞る目印。テスト自身が探している綴りを含むので、ここから後ろは見ない。
    /// 連結して組むのは、この定数の値そのものが本体側の目印と一致してしまうのを避けるため。
    const TEST_MOD: &str = concat!("mod", " tests {");

    /// このビューを構成する全ソースを、コメントを落とした行の集合として返す（#1829）。
    ///
    /// **`include_str!` で数え上げない。** 対象を書き並べる形だと、走査器の穴はいつも
    /// 「少なく拾う側」へ倒れる——`ColumnState` の各フィールドは親モジュールの private なので
    /// `item_list_view/` 配下の**どのファイルからでも**代入でき、一覧に載せ忘れたファイルへ
    /// 1 行足すだけで下の 2 本を迂回できてしまう。ディレクトリを読めば、後から足したファイルも
    /// 自動的に対象に入る。
    fn view_sources() -> Vec<(String, Vec<String>)> {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/presentation/itemviews");
        let mut files = vec![root.join("item_list_view.rs")];
        let mut dirs = vec![root.join("item_list_view")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("ビューのソースを読めない") {
                let path = entry.expect("ソースの列挙に失敗").path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
        assert!(
            files.len() >= 16,
            "走査対象が {} 件しか無い。ディレクトリの読み取りが壊れている",
            files.len()
        );
        files
            .into_iter()
            .map(|path| {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let src = std::fs::read_to_string(&path).expect("ソースを読めない");
                // テスト自身が同じ綴りを含むので、テストモジュールより前だけを見る。
                // コメントも落とす（文言だけで通ると、実装を写し戻しても緑のままになる）。
                let code = src
                    .split(TEST_MOD)
                    .next()
                    .unwrap_or("")
                    .lines()
                    .filter(|line| {
                        let t = line.trim_start();
                        !t.starts_with("//") && !t.starts_with("///")
                    })
                    .map(str::to_owned)
                    .collect();
                (name, code)
            })
            .collect()
    }

    /// `needle` を含む行が、ビューのソース全体で `expected` 行だけであること（#1829）。
    fn assert_single_writer(needle: &str, expected_in: &str, message: &str) {
        let mut found: Vec<String> = Vec::new();
        for (name, code) in view_sources() {
            for line in code.iter().filter(|line| line.contains(needle)) {
                found.push(format!("{name}: {}", line.trim()));
            }
        }
        assert_eq!(
            found.len(),
            1,
            "`{needle}` を書いている場所が 1 つでない（{expected_in} の中だけのはず）。{message}
{found:#?}"
        );
        assert!(
            found[0].starts_with(expected_in),
            "`{needle}` を書いているのが {expected_in} ではない。{message}
{found:#?}"
        );
    }

    /// 列定義の据え付け口が 1 つであること（#1829）。
    ///
    /// 常時オートフィットは「列が変わったら合わせ直す」を **合流点 1 か所**で拾う設計にして
    /// ある。以前は「ヘッダーラベルを作る → `layouter` へ渡す → `metrics` へ代入」の 4 行が
    /// 6 か所へ写されており、そのうち 1 か所で印を立て忘れても**コンパイルは通り他のテストも
    /// 緑のまま**、実機では「可視カラムを切り替えたときだけ合っていない列が残る」形で出る
    /// （#1105 のゲート追随と同じ穴）。写しが復活したらここで赤くする。
    #[test]
    fn the_column_metrics_have_a_single_install_point() {
        assert_single_writer(
            "state.metrics = ",
            "item_list_view.rs",
            "列を作り直す経路が合わせ直しの印（`install_metrics`）を通らなくなる",
        );
        assert_single_writer(
            "state.headers = ",
            "item_list_view.rs",
            "ヘッダーラベルは列幅の下限を決めるので、`relabel_headers` を通らないとロケール切替で合わせ直しが漏れる",
        );
    }

    /// 列幅が config へ向かう口が 1 つであること（#1829）。
    ///
    /// 常時オートフィット中は幅を保存しない、という規則は [`stage_pending_widths`] だけが
    /// 持っている。`pending_widths` へ直に代入する経路が増えると、その経路の幅だけが
    /// `ViewProperties.column_widths` へ漏れ、設定を off に戻した利用者に身に覚えのない幅が
    /// 残る。落ちても**コンパイルは通り、off のテストは全部緑のまま**なので走査で縛る。
    #[test]
    fn column_widths_reach_the_config_through_one_gate() {
        // `take()` は読み出しなので数に入らない。
        assert_single_writer(
            "columns.pending_widths = ",
            "item_list_view.rs",
            "その経路の幅だけが `stage_pending_widths` の門番を素通りして config へ漏れる",
        );
    }

    /// 合わせ直しの印を立てる 3 か所が、それぞれ生きていること（#1829）。
    ///
    /// 幅で見られるのは内容の変化だけ（`always_autofit_widens_...`）。残る 2 つ——ヘッダー
    /// ラベルの作り直しと非同期セルの着地——は**幅が動くとは限らない**（ロケールを変えなければ
    /// ラベルは同じ、「状態」列の値は短い）ので、外から見える結果では守れない。**どちらの
    /// `mark_dirty` を消しても既存テストは全部緑のまま**になるため、印そのものを観測する。
    ///
    /// 実機での症状: 前者は「言語を切り替えるとヘッダーが変わったのに列幅が古いまま」、
    /// 後者は「クラウドの状態が解決しても『状態』列の幅が合わない」。
    #[test]
    fn every_kind_of_change_marks_the_autofit_dirty() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let item = FileItem::new(
            "a.txt".to_string(),
            std::path::PathBuf::from("a.txt"),
            FileType::File,
            1,
            None,
            0,
        );
        view.set_model(Box::new(FileItemModel::new(vec![item])));

        // 1. 内容の変化（`sync_model_layout`）。
        let after_model = view.autofit_dirty_for_test();

        // 2. ヘッダーラベルの作り直し（`relabel_headers`）。ロケール切替がここを通る。
        view.clear_autofit_dirty_for_test();
        view.update_column_headers();
        let after_relabel = view.autofit_dirty_for_test();

        // 3. 非同期セルの着地（`apply_resolved_cell_text`、#1105）。`sync_model_layout` を
        //    通らない唯一の内容変化。
        view.clear_autofit_dirty_for_test();
        let stable_id = view.stable_id(0).expect("行が無い");
        view.apply_resolved_cell_text(
            stable_id,
            crate::presentation::itemviews::columns::STATUS,
            "同期済み".to_string(),
        );
        let after_cell = view.autofit_dirty_for_test();

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(
            after_model,
            "モデルの差し替えで印が立たない（`sync_model_layout` の `mark_dirty` が消えている）"
        );
        assert!(
            after_relabel,
            "ヘッダーラベルの作り直しで印が立たない（`relabel_headers` の `mark_dirty` が消えている）。             ラベルは列幅の下限なので、言語を切り替えても幅が古いままになる"
        );
        assert!(
            after_cell,
            "非同期セルの着地で印が立たない（`apply_resolved_cell_text` の `mark_dirty` が消えている）。             「状態」列（#1105）が解決しても幅が合わない"
        );
    }

    /// 列の自動非表示（#1422）を実物のビューで固定する。純関数（`auto_hide::effective_columns`）の
    /// 規則ではなく、**配線**——`WM_SIZE` の判定し直し・ドラッグ中の見送り・`Layouter` ごと
    /// 差し替える経路での列の入れ直し・設定の切替——を守る。
    ///
    /// 描画は `state.metrics.columns`、当たり判定は `state.layouter` の列を見るので、両者の
    /// 合計幅が一致することも毎回表明する（`install_metrics` の `Some(layouter)` 枝で絞った列を
    /// 入れ直し忘れると、見えない列の上でクリックが当たる）。
    #[test]
    fn auto_hide_follows_the_client_width_through_the_view() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE,
            WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let _guard = auto_hide::AutoHideGuard::set(true);
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let hwnd = view.handle;
        let resize = |width: i32| unsafe {
            let _ = SetWindowPos(hwnd, None, 0, 0, width, 600, SWP_NOZORDER);
        };
        // 見えている列と、描画側・当たり判定側の合計幅。
        let shown = || {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            let ids: Vec<ColumnId> = state.metrics.columns.iter().map(|c| c.column).collect();
            let painted: i32 = state.metrics.columns.iter().map(|c| c.width).sum();
            assert_eq!(
                state.layouter.total_columns_width(),
                painted,
                "当たり判定の列が描画の列と食い違う"
            );
            ids
        };

        resize(4000);
        assert_eq!(shown(), default_visible_columns(), "広ければ全列");
        let (name_w, modified_w, frame) = {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            // 窓幅とクライアント幅の差（縦スクロールバー等）。判定はクライアント幅で行う。
            let frame = 4000 - state.client_width;
            let w = |id| {
                state
                    .metrics
                    .columns
                    .iter()
                    .find(|c| c.column == id)
                    .map(|c| c.width)
                    .expect("列が無い")
            };
            (w(columns::NAME), w(columns::MODIFIED), frame)
        };
        // 名前と更新日時だけが入る幅。種類 → サイズの順に外れる。
        let narrow = name_w + modified_w + 1 + frame;
        let kept = vec![columns::NAME, columns::MODIFIED];

        resize(narrow);
        assert_eq!(shown(), kept, "狭めると優先度の低い列から外れる");
        resize(4000);
        assert_eq!(shown(), default_visible_columns(), "広げれば戻る");

        // ドラッグ中は判定しない（`ColResize` は並び順 index で列を持つ）。
        resize(narrow);
        if let Some(state) = unsafe { state_mut(hwnd) } {
            state.columns.resize = Some(ColResize {
                col_index: 0,
                start_x: 0,
                orig_width: name_w,
            });
        }
        resize(4000);
        assert_eq!(shown(), kept, "ドラッグ中は列を増減しない");
        if let Some(state) = unsafe { state_mut(hwnd) } {
            state.columns.resize = None;
        }

        // `Layouter` ごと差し替える経路（表示モード切替）でも絞った列が入る。
        resize(narrow);
        let _ = apply_display_geometry(hwnd, Some(ViewMode::Grid), None);
        let _ = apply_display_geometry(hwnd, Some(ViewMode::List), None);
        assert_eq!(
            shown(),
            kept,
            "表示モードを往復しても狭いままなら外れたまま"
        );

        // 設定を切れば、狭いままでも全列へ戻る。
        set_auto_hide_columns_enabled(false);
        view.refresh_column_layout();
        assert_eq!(shown(), default_visible_columns(), "無効なら外さない");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 全列オートフィットで列が縮み、空いた幅へ隠れていた列が戻ったら、**戻った列も測る**
    /// （#1422・PR#2381 レビュー P2）。測らないと、戻った列は既定幅のまま省略され、その幅で
    /// 非表示の判定もされない。
    ///
    /// 新しく作ったビューは幅の上書きを持たないので、「見えている全列に上書きがある」＝
    /// 「見えている全列を測った」と読める。
    #[test]
    fn fitting_all_columns_also_fits_the_columns_it_brings_back() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE,
            WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let _guard = auto_hide::AutoHideGuard::set(true);
        // 保存へ渡す幅は常時オートフィットが off のときだけ載る（`stage_pending_widths`）。
        let _fit = autofit::AutoFitGuard::set(false);
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let hwnd = view.handle;
        let resize = |width: i32| unsafe {
            let _ = SetWindowPos(hwnd, None, 0, 0, width, 600, SWP_NOZORDER);
        };
        // 名前もサイズも短い 1 件。内容へ合わせると両列とも既定幅より大きく縮む。
        view.set_model(Box::new(FileItemModel::new(vec![FileItem::new(
            "a.txt".to_string(),
            std::path::PathBuf::from("a.txt"),
            FileType::File,
            1,
            None,
            0,
        )])));

        resize(4000);
        let (full, frame) = {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            let full: i32 = state.metrics.columns.iter().map(|c| c.width).sum();
            (full, 4000 - state.client_width)
        };
        // 既定幅では 1px 足りず、最も先に外れる種類列だけが隠れる幅。
        resize(full - 1 + frame);
        let ids = |state: &ViewState| -> Vec<ColumnId> {
            state.metrics.columns.iter().map(|c| c.column).collect()
        };
        {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            assert!(
                !ids(state).contains(&columns::TYPE),
                "前提が崩れている: 種類列が隠れていない"
            );
        }

        assert!(view.autofit_all_columns(), "オートフィットできない");

        let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
        assert!(
            ids(state).contains(&columns::TYPE),
            "前提が崩れている: 縮めても種類列が戻らない"
        );
        let unmeasured: Vec<ColumnId> = ids(state)
            .into_iter()
            .filter(|c| !state.columns.widths.contains_key(c))
            .collect();
        assert!(
            unmeasured.is_empty(),
            "戻ってきた列が測られていない: {unmeasured:?}"
        );
        let pending = state.columns.pending_widths.clone().unwrap_or_default();
        // 1 回目に測った列（名前）と、戻ってきて 2 回目に測った列（種類）の両方が保存へ渡る。
        // pending は上書きなので、回ごとに渡すと最後の回の列しか残らない。
        for column in [columns::NAME, columns::TYPE] {
            assert!(
                pending.contains_key(column.as_str()),
                "{} の幅が保存へ渡らない: {pending:?}",
                column.as_str()
            );
        }
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 右ボタンの押下の振り分け（#1436）を実物のビューへ送って固定する。
    ///
    /// 既定設定では**行の上は右ドラッグの保留**（#590）、余白はジェスチャの追跡。ダブルクリック
    /// （`CS_DBLCLKS` の下で素早く押し直した 2 回目）も押下と同じに扱う。追跡中の
    /// `WM_MOUSEMOVE` はメッセージの座標で方向を積む。
    #[test]
    fn right_press_routes_rows_to_drag_and_blank_to_gesture() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::mouse_gesture::Gesture;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SWP_NOZORDER, SendMessageW, SetWindowPos,
            WINDOW_EX_STYLE, WM_CAPTURECHANGED, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        unsafe {
            let _ = SetWindowPos(view.handle, None, 0, 0, 800, 600, SWP_NOZORDER);
        }
        let item = FileItem::new(
            "a.txt".to_string(),
            std::path::PathBuf::from("a.txt"),
            FileType::File,
            1,
            None,
            0,
        );
        view.set_model(Box::new(FileItemModel::new(vec![item])));

        let hwnd = view.handle;
        let pack = |x: i32, y: i32| LPARAM(dnd::pack_point(x, y));
        // ドラッグ候補の点（行の上）と、行にもヘッダーにも当たらない余白の点を探す。
        let (row_pt, blank_pt) = {
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            let row = (0..600)
                .step_by(2)
                .flat_map(|y| (0..400).step_by(10).map(move |x| (x, y)))
                .find(|&(x, y)| dnd::drag_candidate_index(state, x, y).is_some())
                .expect("行の上の点が見つからない");
            let blank = (300, 560);
            assert!(
                state.layouter.hit_test(blank.0, blank.1).is_none(),
                "前提が崩れている: 余白のつもりの点が行に当たる"
            );
            (row, blank)
        };
        let routed = |msg: u32, (x, y): (i32, i32)| -> (bool, bool) {
            unsafe {
                SendMessageW(hwnd, msg, Some(WPARAM(0)), Some(pack(x, y)));
            }
            let state = unsafe { state_mut(hwnd) }.expect("状態が無い");
            let r = (state.gesture.is_some(), state.dnd.rdrag.is_some());
            unsafe {
                SendMessageW(hwnd, WM_CAPTURECHANGED, Some(WPARAM(0)), Some(LPARAM(0)));
            }
            r
        };

        let on_row = routed(WM_RBUTTONDOWN, row_pt);
        let on_blank = routed(WM_RBUTTONDOWN, blank_pt);
        let dbl_on_blank = routed(WM_RBUTTONDBLCLK, blank_pt);

        // 余白で押して左へ 1 画ぶん動かすと、`L` が積まれる。
        unsafe {
            SendMessageW(
                hwnd,
                WM_RBUTTONDOWN,
                Some(WPARAM(0)),
                Some(pack(blank_pt.0, blank_pt.1)),
            );
            SendMessageW(
                hwnd,
                WM_MOUSEMOVE,
                Some(WPARAM(0)),
                Some(pack(blank_pt.0 - 100, blank_pt.1)),
            );
        }
        let traced = unsafe { state_mut(hwnd) }
            .and_then(|s| s.gesture.as_ref().map(|p| p.gesture_for_test().clone()));
        unsafe {
            SendMessageW(hwnd, WM_CAPTURECHANGED, Some(WPARAM(0)), Some(LPARAM(0)));
            let _ = DestroyWindow(host);
        }

        assert_eq!(
            on_row,
            (false, true),
            "既定設定で行の上の右押下が右ドラッグの保留に入らない（右ドラッグのコピー/移動が死ぬ）"
        );
        assert_eq!(
            on_blank,
            (true, false),
            "余白の右押下でジェスチャが始まらない"
        );
        assert_eq!(
            dbl_on_blank,
            (true, false),
            "素早い押し直し（WM_RBUTTONDBLCLK）でジェスチャが始まらない（離した位置でメニューが開く）"
        );
        assert_eq!(
            traced,
            Some(Gesture::parse("L").unwrap()),
            "WM_MOUSEMOVE の座標で方向が積まれない"
        );
    }

    /// 予約済みのタイマーは、列ドラッグの最中には合わせ直さない（PR#1983 レビュー P2）。
    ///
    /// `arm_if_dirty` が抑えるのは**新しい予約**だけで、張ってから 150ms 以内に境界を掴むと
    /// 予約済みのタイマーがドラッグの最中に起きる。そこで全列の幅が入れ替わると、次の
    /// `WM_MOUSEMOVE` は掴んだ列だけを `resize.orig_width` 基準で書き戻すので、避けたはずの
    /// 「見た目だけ跳ねる」がそのまま起きる。**手を離したら見送ったぶんが張り直される**ことも
    /// 併せて見る（見送るだけだと、カーソルが動かないかぎり二度と合わない）。
    #[test]
    fn a_pending_autofit_waits_until_the_column_drag_ends() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let _guard = autofit::AutoFitGuard::set(true);
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1400,
                800,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let long = "とても長いファイル名のサンプル_0123456789_0123456789.txt";
        let items: Vec<FileItem> = [long, "a.txt"]
            .iter()
            .map(|name| {
                FileItem::new(
                    (*name).to_string(),
                    std::path::PathBuf::from(name),
                    FileType::File,
                    1,
                    None,
                    0,
                )
            })
            .collect();
        view.set_model(Box::new(FileItemModel::new(items)));

        let name_width = || -> i32 {
            unsafe { state_mut(view.handle) }
                .and_then(|s| s.metrics.columns.first().map(|c| c.width))
                .expect("名前列が無い")
        };
        let before = name_width();

        // タイマーが起きる前に境界を掴む（＝予約済みのまま `resize` が立つ）。
        begin_column_resize(view.handle, 0, before);
        autofit::run_pending(view.handle);
        let during_drag = name_width();
        let still_dirty = view.autofit_dirty_for_test();

        // 手を離すと張り直され、そこで初めて合う。
        let armed_after_drag = finish_column_resize(view.handle);
        let rearmed = unsafe { KillTimer(Some(view.handle), AUTOFIT_TIMER_ID) }.is_ok();

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(
            during_drag, before,
            "ドラッグ中にタイマーが合わせ直した（掴んでいる列が次の WM_MOUSEMOVE で書き戻され、幅が跳ねる）"
        );
        assert!(
            still_dirty,
            "見送ったのに印まで落としている（手を離しても合わせ直しが来ない）"
        );
        assert!(
            armed_after_drag,
            "前提が崩れている: リサイズを確定できていない"
        );
        assert!(
            rearmed,
            "手を離しても合わせ直しのタイマーが張り直されていない（カーソルが動かないかぎり合わないまま）"
        );
    }

    /// 常時オートフィット（#1829）を入口から通す。
    ///
    /// **`WM_TIMER` を自分で送ってはいけない。** 送ると `run_pending` が無条件に走るので、
    /// 印と実行を繋ぐ `WM_PAINT` の張り出し（`arm_if_dirty`）を消しても緑のまま通る（実測。
    /// 最初に書いたこの形はその変異を生かした）。実ウィンドウを立てて「モデルを入れる →
    /// 描く」まで送り、**あとは本物のタイマーが起きるのをメッセージループを回して待つ**。
    ///
    /// off 側は待てない（何も起きないことを待つと締切ぶん必ず眠る）ので、`KillTimer` が失敗する
    /// ＝**タイマーがそもそも張られていない**ことを直接見る。
    ///
    /// 併せて **on の間は幅を保存しない**ことも見る（`take_pending_column_widths` が `None`）。
    /// ここが落ちると、開いたフォルダーの数だけ内容幅が config へ溜まる。
    #[test]
    fn always_autofit_widens_the_name_column_and_never_persists_it() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            SendMessageW, TranslateMessage, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::{PCWSTR, w};

        // 名前列の既定幅にはとても収まらない、長い名前を 1 件だけ混ぜる。
        let long = "とても長いファイル名のサンプル_0123456789_0123456789_0123456789.txt";
        let items: Vec<FileItem> = ["a.txt", long, "b.txt"]
            .iter()
            .map(|name| {
                FileItem::new(
                    (*name).to_string(),
                    std::path::PathBuf::from(name),
                    FileType::File,
                    1,
                    None,
                    0,
                )
            })
            .collect();

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                // 幅の上限はクライアント幅なので、名前列が伸びられる広さを与える。
                WS_POPUP | WS_CLIPCHILDREN | WS_VISIBLE,
                -30000,
                -30000,
                1400,
                800,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let name_width = |view: &ItemListView| -> i32 {
            unsafe { state_mut(view.handle) }
                .and_then(|s| s.metrics.columns.first().map(|c| c.width))
                .expect("名前列が無い")
        };
        // 一覧を入れて 1 度描かせる。ここまでが「利用者の操作で起きること」で、あとは
        // ビュー自身が張ったタイマーの仕事。
        let drive = |view: &ItemListView| {
            view.set_model(Box::new(FileItemModel::new(items.clone())));
            unsafe {
                SendMessageW(view.handle, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
            }
        };
        // 幅が動くまでメッセージを回して待つ。`WM_TIMER` は待ち行列が空になって初めて作られる
        // ので、回すこと自体が待ちになる。締切は共通の `wait::until` に預ける——自前の秒数を
        // 置くと、負荷で追い出されただけの回も「張られていない」と同じ形で落ちる（#1689）。
        let pump_until_widened = |view: &ItemListView, from: i32| -> i32 {
            crate::tests::wait::until(
                || {
                    let mut msg = MSG::default();
                    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        unsafe {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    name_width(view) != from
                },
                "常時オートフィットの合わせ直し（#1829）",
            );
            name_width(view)
        };

        let theme = Theme::new(&None);

        // off: タイマーがそもそも張られず、幅も動かない。
        let (default_width, off_armed, off_after) = {
            let _guard = autofit::AutoFitGuard::set(false);
            let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
            let before = name_width(&view);
            drive(&view);
            // 張られていれば消せる＝`Ok`、張られていなければ `Err`。
            let armed = unsafe { KillTimer(Some(view.handle), AUTOFIT_TIMER_ID) }.is_ok();
            (before, armed, name_width(&view))
        };

        // on: 本物のタイマーで名前列が内容へ広がり、かつ保存へは載らない。
        let (on_after, pending) = {
            let _guard = autofit::AutoFitGuard::set(true);
            let view = ItemListView::new(host, 2, &theme).expect("一覧ビューを作れない");
            drive(&view);
            let after = pump_until_widened(&view, default_width);
            (after, view.take_pending_column_widths())
        };

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(
            !off_armed,
            "設定 off なのに合わせ直しのタイマーが張られている（#1829 はオプトイン）"
        );
        assert_eq!(
            off_after, default_width,
            "設定 off なのに列幅が動いた（#1829 はオプトイン）"
        );
        assert!(
            on_after > default_width,
            "設定 on でも名前列が内容へ広がっていない（既定 {default_width} → {on_after}）。             印（`sync_model_layout`）・張り出し（`WM_PAINT` の `arm_if_dirty`）・実行             （`WM_TIMER`）のどれかが切れている"
        );
        assert!(
            pending.is_none(),
            "常時オートフィットの幅が保存へ載っている（#1829）。開いたフォルダーの数だけ             `ViewProperties.column_widths` へ内容幅が溜まる: {pending:?}"
        );
    }

    /// 本番の送り手 [`ItemListView::post_nav_edge`] で `ILVM_NAV_EDGE` を投函し、この
    /// スレッドのキューから汲み出して配送する。`wparam` を直書きして `SendMessageW` すると
    /// 送り手のエンコード（to_end / extend の bit 割り付け）がテストを通らない。
    fn post_nav_edge_and_pump(view: &ItemListView, to_end: bool, extend: bool) {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        };
        view.post_nav_edge(to_end, extend);
        let mut msg = MSG::default();
        let mut delivered = 0;
        unsafe {
            while PeekMessageW(
                &mut msg,
                Some(view.handle),
                ILVM_NAV_EDGE,
                ILVM_NAV_EDGE,
                PM_REMOVE,
            )
            .as_bool()
            {
                DispatchMessageW(&msg);
                delivered += 1;
            }
        }
        assert_eq!(delivered, 1, "投函した ILVM_NAV_EDGE が 1 通届いていない");
    }

    /// `(to_end, extend)` の 4 通りが `wparam` を往復して元に戻る（送り手と受け口の bit の
    /// 割り付けが食い違うと、`Ctrl+End` が範囲選択になる・`Ctrl+Shift+End` がマークを付けない）。
    #[test]
    fn nav_edge_wparam_round_trips() {
        for to_end in [false, true] {
            for extend in [false, true] {
                assert_eq!(
                    decode_nav_edge(encode_nav_edge(to_end, extend)),
                    (to_end, extend)
                );
            }
        }
        assert_ne!(
            encode_nav_edge(true, false),
            encode_nav_edge(false, true),
            "to_end と extend が同じ bit に載っている"
        );
    }

    /// `ILVM_NAV_EDGE`（#1390）が実キー押下（`WM_KEYDOWN` の Home/End）と同じ
    /// `input::apply_nav` を通り、行き先の計算とチェック連動（Shift 相当の `extend`）が
    /// 一致することを確かめる。
    #[test]
    fn edge_nav_message_moves_focus_and_extends_checks() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let items: Vec<FileItem> = (0..50)
            .map(|i| {
                FileItem::new(
                    format!("item{i}.txt"),
                    std::path::PathBuf::from(format!("item{i}.txt")),
                    FileType::File,
                    1,
                    None,
                    0,
                )
            })
            .collect();
        view.set_model(Box::new(FileItemModel::new(items)));

        {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            state.selection.select_single(25);
        }

        // extend=false（to_end=false）: フォーカスだけ先頭へ動き、チェックには触れない。
        post_nav_edge_and_pump(&view, false, false);
        let focus_after_home =
            unsafe { state_mut(view.handle) }.and_then(|s| s.selection.current());
        assert_eq!(focus_after_home, Some(0), "先頭へ移動していない");
        let checked_after_home = unsafe { state_mut(view.handle) }
            .map(|s| s.selection.checked_indices())
            .unwrap_or_default();
        assert!(
            checked_after_home.is_empty(),
            "extend=false なのにチェックが付いた: {checked_after_home:?}"
        );

        // 3 と 5 を事前チェックしてから、25 起点で末尾へ Shift 拡張（to_end=true, extend=true）。
        {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            state.selection.set_checked(3, true);
            state.selection.set_checked(5, true);
            state.selection.select_single(25);
        }
        post_nav_edge_and_pump(&view, true, true);
        let focus_after_end = unsafe { state_mut(view.handle) }.and_then(|s| s.selection.current());
        assert_eq!(focus_after_end, Some(49), "末尾へ移動していない");
        let checked_after_end: std::collections::BTreeSet<usize> =
            unsafe { state_mut(view.handle) }
                .map(|s| s.selection.checked_indices().into_iter().collect())
                .unwrap_or_default();
        for i in 25..=49 {
            assert!(
                checked_after_end.contains(&i),
                "範囲拡張（25..=49）でチェックが連動していない: {i}"
            );
        }
        for i in [3usize, 5] {
            assert!(
                checked_after_end.contains(&i),
                "範囲外の既存チェックが消えた: {i}"
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// ツリーは単独選択なので、`extend`（`Ctrl+Shift+End`）でも範囲選択・チェックをせず
    /// 末尾へ移るだけ（#1390）。`handle_edge_nav` のツリー分岐を外して `apply_nav` へ流すと
    /// 範囲とチェックが付いて落ちる。
    #[test]
    fn edge_nav_in_tree_mode_ignores_extend() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");

        let theme = Theme::new(&None);
        let view = ItemListView::new_tree(host, 1, &theme).expect("ツリービューを作れない");
        let items: Vec<FileItem> = (0..10)
            .map(|i| {
                FileItem::new(
                    format!("dir{i}"),
                    std::path::PathBuf::from(format!("dir{i}")),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        view.set_model(Box::new(FileItemModel::new(items)));
        {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            state.selection.select_single(3);
        }

        post_nav_edge_and_pump(&view, true, true);

        let (current, selected, checked) = unsafe { state_mut(view.handle) }
            .map(|s| {
                (
                    s.selection.current(),
                    s.selection.selected_indices(),
                    s.selection.checked_indices(),
                )
            })
            .expect("ビューの状態が無い");
        assert_eq!(current, Some(9), "末尾のノードへ移動していない");
        assert_eq!(selected, vec![9], "ツリーで範囲選択された");
        assert!(checked.is_empty(), "ツリーでチェックが付いた: {checked:?}");

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// 端ループ（#1482）の配線テスト用に、ホスト窓とビューを作る。
    fn wrap_test_view(names: &[&str], mode: Option<ViewMode>, group: bool) -> (HWND, ItemListView) {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::{FileItem, FileType};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        if let Some(mode) = mode {
            view.set_view_mode(mode);
        }
        let items: Vec<FileItem> = names
            .iter()
            .map(|n| {
                FileItem::new(
                    n.to_string(),
                    std::path::PathBuf::from(n),
                    FileType::File,
                    1,
                    None,
                    0,
                )
            })
            .collect();
        let mut model = FileItemModel::new(items);
        if group {
            // 頭文字バケット（#880）。名前の頭文字ごとに 1 グループ。
            model.set_group_role(Some(SortRole::Name));
        }
        view.set_model(Box::new(model));
        (host, view)
    }

    /// 実キー経路（`WM_KEYDOWN`）でキーを 1 打する。
    ///
    /// 受け手（`input::handle_keydown` / `group_focus::handle_keydown`）は本物の
    /// `GetKeyState(VK_SHIFT)` を読む。スレッドが生まれた瞬間に机上で押されていた修飾キーを
    /// 引き継ぐと ↑↓ が範囲選択になり端で回らないので、送る直前に下ろす（#2690）。
    fn press(view: &ItemListView, vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) {
        unsafe {
            crate::presentation::key_state_test_support::release_modifier_keys();
            SendMessageW(
                view.handle,
                WM_KEYDOWN,
                Some(WPARAM(vk.0 as usize)),
                Some(LPARAM(0)),
            );
        }
    }

    /// 実キー経路で Shift+キーを 1 打する（修飾キーは Shift だけが立った状態で送る）。
    fn press_with_shift(
        view: &ItemListView,
        vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY,
    ) {
        unsafe {
            crate::presentation::key_state_test_support::hold_shift();
            SendMessageW(
                view.handle,
                WM_KEYDOWN,
                Some(WPARAM(vk.0 as usize)),
                Some(LPARAM(0)),
            );
            crate::presentation::key_state_test_support::release_modifier_keys();
        }
    }

    fn current_of(view: &ItemListView) -> Option<usize> {
        unsafe { state_mut(view.handle) }.and_then(|s| s.selection.current())
    }

    /// 詳細表示（グループ無し）で、実キーの ↑↓ が端で回る（有効時）／止まる（無効時）。
    /// `apply_nav` の `wrap_target` 呼び出しや `handle_keydown` の `wrap` 引数の配線を外すと落ちる。
    /// Shift+↑ が回らないことは `real_shift_up_does_not_wrap_at_the_edge_in_details_view` で固定する。
    #[test]
    fn real_up_down_keys_wrap_at_the_edges_in_details_view() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];

        {
            let _guard = input::CursorWrapGuard::set(true);
            let (host, view) = wrap_test_view(&names, None, false);
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .selection
                .select_single(0);
            press(&view, VK_UP);
            assert_eq!(
                current_of(&view),
                Some(4),
                "wrap 有効: 先頭の ↑ が末尾へ回らない"
            );
            press(&view, VK_DOWN);
            assert_eq!(
                current_of(&view),
                Some(0),
                "wrap 有効: 末尾の ↓ が先頭へ回らない"
            );
            press(&view, VK_DOWN);
            assert_eq!(current_of(&view), Some(1), "途中の ↓ が 1 行進まない");
            unsafe {
                let _ = DestroyWindow(host);
            }
        }
        {
            let _guard = input::CursorWrapGuard::set(false);
            let (host, view) = wrap_test_view(&names, None, false);
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .selection
                .select_single(0);
            press(&view, VK_UP);
            assert_eq!(current_of(&view), Some(0), "wrap 無効: 先頭の ↑ で動いた");
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .selection
                .select_single(4);
            press(&view, VK_DOWN);
            assert_eq!(current_of(&view), Some(4), "wrap 無効: 末尾の ↓ で動いた");
            unsafe {
                let _ = DestroyWindow(host);
            }
        }
    }

    /// 詳細表示で、端ループが有効でも実キーの Shift+↑ / Shift+↓ は端で回らない（範囲選択のまま
    /// 端に留まる）。`input::handle_keydown` が
    /// `GetKeyState(VK_SHIFT)` を読まずに `false` を渡すと落ちる（`wrap_target` の純関数テストでは
    /// 届かない配線）。
    #[test]
    fn real_shift_up_does_not_wrap_at_the_edge_in_details_view() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let _guard = input::CursorWrapGuard::set(true);
        let (host, view) = wrap_test_view(&["a.txt", "b.txt", "c.txt"], None, false);
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(0);
        press_with_shift(&view, VK_UP);
        assert_eq!(current_of(&view), Some(0), "先頭の Shift+↑ が末尾へ回った");
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(2);
        press_with_shift(&view, VK_DOWN);
        assert_eq!(current_of(&view), Some(2), "末尾の Shift+↓ が先頭へ回った");
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// グループ表示のグリッドで、先頭アイテムの ↑ は見出しへ乗り（アイテムへは回らない）、
    /// 見出しからのさらなる ↑ で末尾アイテムへ回り、末尾の ↓ で先頭アイテムへ回る。
    /// `apply_nav` で grid_group 分岐と `wrap_target` の順を入れ替える・`grid_group_nav` の
    /// 端で回さない・`group_focus::handle_keydown` の `wrap_keep` を外す、のどれでも落ちる。
    #[test]
    fn real_up_down_keys_wrap_through_headers_in_grouped_grid() {
        use crate::presentation::itemviews::item_list_view::group_focus::{FocusSpot, spot};
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let _guard = input::CursorWrapGuard::set(true);
        let (host, view) = wrap_test_view(
            &["a1.txt", "a2.txt", "b1.txt", "b2.txt"],
            Some(ViewMode::Grid),
            true,
        );
        let focus_spot =
            |view: &ItemListView| spot(unsafe { state_mut(view.handle) }.expect("状態"));
        assert!(
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .layouter
                .group_layout()
                .is_some(),
            "前提: グループ表示になっていない"
        );
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(0);

        press(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Header(0),
            "先頭アイテムの ↑ は先頭の見出しへ乗る（アイテムへ回らない）"
        );
        press(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Item(3),
            "見出し上の ↑ が末尾アイテムへ回らない"
        );
        press(&view, VK_DOWN);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Item(0),
            "末尾アイテムの ↓ が先頭アイテムへ回らない"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// グループ表示のグリッドで、端ループが有効でも実キーの Shift+↑ / Shift+↓ は回らない。
    /// アイテム上のキーは `input::handle_keydown`（`grid_group_nav`）が、見出し上のキーは
    /// `group_focus::handle_keydown`（`wrap_keep`）が Shift を読む。前者が `false` を渡すと先頭の
    /// Shift+↑ が見出しへ乗り、後者が `false` を渡すと見出し上の Shift+↑ が末尾へ回って落ちる。
    #[test]
    fn real_shift_up_down_keys_do_not_wrap_in_grouped_grid() {
        use crate::presentation::itemviews::item_list_view::group_focus::{FocusSpot, spot};
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let _guard = input::CursorWrapGuard::set(true);
        let (host, view) = wrap_test_view(
            &["a1.txt", "a2.txt", "b1.txt", "b2.txt"],
            Some(ViewMode::Grid),
            true,
        );
        let focus_spot =
            |view: &ItemListView| spot(unsafe { state_mut(view.handle) }.expect("状態"));
        assert!(
            unsafe { state_mut(view.handle) }
                .expect("状態")
                .layouter
                .group_layout()
                .is_some(),
            "前提: グループ表示になっていない"
        );
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(0);
        press_with_shift(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Item(0),
            "先頭アイテムの Shift+↑ が見出しへ乗った／回った"
        );
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(3);
        press_with_shift(&view, VK_DOWN);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Item(3),
            "末尾アイテムの Shift+↓ が先頭へ回った"
        );
        // 見出しへは先頭アイテムから Shift 無しの ↑ で乗る（見出しのフォーカスは
        // `select_single` では外れないので、見出し上の確認は最後に置く）。
        unsafe { state_mut(view.handle) }
            .expect("状態")
            .selection
            .select_single(0);
        press(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Header(0),
            "前提: 見出しへ乗る"
        );
        press_with_shift(&view, VK_UP);
        assert_eq!(
            focus_spot(&view),
            FocusSpot::Header(0),
            "見出し上の Shift+↑ が末尾アイテムへ回った"
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// ドラッグ開始の門番（#656）が拒む種類と、ピン行の例外（#1899）。
    ///
    /// ドライブルートとクラウドサービスのルートは**ピン留めできる**（`is_real_location` が
    /// 弾くのはセクション見出しだけ）。この 2 つを転送元の禁止条件のまま扱うと、
    /// `WM_LBUTTONDOWN` が `try_begin_external_drag` へ到達せず「ピンにはできるのに並べ替え
    /// だけできない行」が残る——並べ替えの実装が全部正しくても、入口が無い（PR#1903 レビュー
    /// P2）。
    ///
    /// 例外にするのは**掴めるようにするところまで**で、転送元になれないことは変えない。
    /// 呼び出し側は同じ述語をもう一度引いて、真なら OLE ドラッグ（`CF_HDROP`）を作らず手動
    /// 内部 D&D へ直行させる——載せてしまうと、ドライブルートのピンが「`C:\` のドラッグ」と
    /// して外へ出て、別ボリュームへ落とすとドライブ丸ごとのコピーになる。
    #[test]
    fn drive_and_service_roots_are_undraggable_sources_but_still_grabbable_as_pins() {
        use std::path::Path;

        // ここに書くのは**ツリーのピンノードが実際に持つ `FileItem.path`**（`add_pin_to_tree` が
        // 載せる `VirtualPath::to_path_buf()`）で、正規 URL ではない。その差が効く——GD / Box は
        // `to_path_buf()` が**セグメントの ID だけ**を返す（`virtual_path.rs` の `GoogleDrive` /
        // `Box` 分岐）ので、サービスルートをピン留めしても `root` / `0` という相対パスになり、
        // 合成コンテナともドライブルートとも判定されず**元から掴めていた**。掴めなかったのは
        // ドライブルートと、疑似パスを `Physical` で持つ SharePoint / OneDrive のルート・
        // サイト・プレースホルダーだけ。
        //
        // (パス, 転送元にできないか, 通常行で掴めないか, ピン行で掴めないか, ピン行で OLE を
        //  避けるか, 説明)。期待値は式から導かず 1 つずつ書く。
        let cases: &[(&str, bool, bool, bool, bool, &str)] = &[
            ("C:\\", true, true, false, true, "ドライブルート"),
            (
                "sharepoint-root://",
                true,
                true,
                false,
                true,
                "SharePoint のサービスルート（合成コンテナ）",
            ),
            (
                "onedrive-personal://",
                true,
                true,
                false,
                true,
                "OneDrive のプレースホルダー（合成コンテナ）",
            ),
            (
                "root",
                false,
                false,
                false,
                false,
                "Google Drive のルート（ID へ潰れるので元から掴めていた）",
            ),
            (
                "C:\\Users\\foo",
                false,
                false,
                false,
                false,
                "実フォルダー（ピンでも従来どおり OLE ドラッグ）",
            ),
            (
                "C:\\Users\\foo\\a.txt",
                false,
                false,
                false,
                false,
                "実ファイル",
            ),
        ];

        for (path, undraggable, blocked_plain, blocked_pin, record_only, why) in cases {
            let p = Path::new(path);
            assert_eq!(
                undraggable_source(p),
                *undraggable,
                "転送元にできないか: {why}"
            );
            assert_eq!(
                blocks_drag_start(p, false),
                *blocked_plain,
                "通常行のドラッグ開始を止めるか: {why}"
            );
            assert_eq!(
                blocks_drag_start(p, true),
                *blocked_pin,
                "ピン行のドラッグ開始を止めるか: {why}"
            );
            assert_eq!(
                record_only_drag(p, true),
                *record_only,
                "ピン行で OLE を避けるか: {why}"
            );
            // 通常行は今までどおり OLE を試す（ピン行の例外がここへ漏れていない）。
            assert!(!record_only_drag(p, false), "通常行は OLE を試す: {why}");
        }
    }

    /// 無効化のテストで使うクライアント幅。**列の合計幅より広い**値にしてあり、その差が
    /// 交互行色（#1430）の帯が列より右へ露出する幅＝#1933 で揃えた差になる。
    const CLIENT_WIDTH: i32 = 900;

    /// 交互行色（#1430）の帯の色。値そのものには意味が無く、`Some` かどうかだけを見る。
    const STRIPE: COLORREF = COLORREF(0x0000_0010);

    /// 詳細表示の `Layouter`（列 4 本・行高 20・ヘッダー 24）。
    fn detail_layouter() -> Layouter {
        let mut l = Layouter::new(build_metrics(96, false, None));
        l.set_item_count(50);
        l.set_viewport_height(224);
        l
    }

    /// テスト用のラベル行高（96 DPI・タイプランプ Body 14px の実測値）。
    ///
    /// 幾何の算術だけを見るテストは実フォントに依存させず、この値を明示して渡す。**実測と
    /// 描画の一致**（この高さの枠に単一行のラベルが収まること）は実フォントを使う
    /// `renderer::tests` 側が守る。
    const TEST_LABEL_LINE_HEIGHT: i32 = 19;

    /// グリッド表示の `Layouter`（列を持たない。セル幾何は `GridMetrics` が担う）。
    fn grid_layouter() -> Layouter {
        let mut l = Layouter::new(build_grid_metrics(
            96,
            IconSize::default(),
            TEST_LABEL_LINE_HEIGHT,
        ));
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(grid_metrics(
            96,
            IconSize::default(),
            TEST_LABEL_LINE_HEIGHT,
        ));
        l.set_item_count(50);
        l.set_viewport_width(400);
        l.set_viewport_height(400);
        l
    }

    #[test]
    fn the_invalid_rect_of_a_row_spans_every_column() {
        let l = detail_layouter();
        let r = item_invalid_rect(ViewMode::List, &l, HEADER_HEIGHT, 1, None, CLIENT_WIDTH)
            .expect("行 1 は可視");
        assert_eq!(r.left, 0);
        assert_eq!(r.right, l.total_columns_width(), "全列を覆うこと");
        assert_eq!(r.top, HEADER_HEIGHT + ROW_HEIGHT);
        assert_eq!(r.bottom, HEADER_HEIGHT + ROW_HEIGHT * 2);
    }

    /// #1933: 交互行色（#1430）の帯はクライアント幅いっぱいなので、**無効化もその幅**。
    ///
    /// 塗る幅（`renderer::draw_rows`）・判定する幅（`renderer::item_touches`）と同じ
    /// `renderer::item_extent_rect` を通すことでこれが揃う。ここだけ列の合計幅で止めると、
    /// 帯の側の見た目が 1 行単位で変わるもの（行ごとのタグ色帯・罫線）を足したときに
    /// **列より右だけが静かに更新されなくなる**——`InvalidateRect` は狭い矩形を黙って受ける。
    #[test]
    fn a_striped_row_is_invalidated_across_the_client_width() {
        let l = detail_layouter();
        assert!(
            l.total_columns_width() < CLIENT_WIDTH,
            "列の合計幅がクライアントより狭い前提（この差が #1933 の穴）"
        );

        let striped = item_invalid_rect(
            ViewMode::List,
            &l,
            HEADER_HEIGHT,
            1,
            Some(STRIPE),
            CLIENT_WIDTH,
        )
        .expect("行 1 は可視");
        assert_eq!(striped.left, 0);
        assert_eq!(striped.right, CLIENT_WIDTH, "帯と同じ幅で無効化すること");
        assert_eq!(
            (striped.top, striped.bottom),
            (HEADER_HEIGHT + ROW_HEIGHT, HEADER_HEIGHT + ROW_HEIGHT * 2),
            "縦は動かさない"
        );

        // 帯オフ（オプトインの既定）では #1430 以前の幾何のまま。
        let plain = item_invalid_rect(ViewMode::List, &l, HEADER_HEIGHT, 1, None, CLIENT_WIDTH)
            .expect("行 1 は可視");
        assert_eq!(plain.right, l.total_columns_width(), "帯オフで広げている");

        // 横スクロールぶんで列がクライアントより広いときは狭めない。
        let narrow = item_invalid_rect(ViewMode::List, &l, HEADER_HEIGHT, 1, Some(STRIPE), 10)
            .expect("行 1 は可視");
        assert_eq!(narrow.right, l.total_columns_width(), "列より狭めている");

        // ツリーは帯を敷かないモード（`renderer::view_stripe_color`）。塗り色が立っていても
        // 広げない——判断は `item_invalid_rect` の中にあるので、ここで解決せずに渡して検査する。
        let tree = item_invalid_rect(
            ViewMode::Tree,
            &l,
            HEADER_HEIGHT,
            1,
            Some(STRIPE),
            CLIENT_WIDTH,
        )
        .expect("行 1 は可視");
        assert_eq!(tree.right, l.total_columns_width(), "ツリーで広げている");
    }

    /// #1933: グリッドは帯を敷かないので、**ビューの塗り色が立っていても**セルの幾何のまま。
    /// セルは隙間なく並ぶので、広げると 1 セルの無効化がその行のセル全部を巻き込む。
    ///
    /// 帯を敷くモードかの解決は `item_invalid_rect` の中（`renderer::view_stripe_color`）に
    /// あるので、ここは解決前の `alternating_fill` を素で渡して**この関数自身**を検査する。
    #[test]
    fn a_grid_cell_is_never_widened_to_the_client_width() {
        let l = grid_layouter();
        let cell = l.cell_rect(3).expect("セル 3 は可視");
        let r = item_invalid_rect(ViewMode::Grid, &l, 0, 3, Some(STRIPE), CLIENT_WIDTH)
            .expect("セル 3 は可視");
        assert_eq!(r.left, cell.x);
        assert_eq!(r.right, cell.x + cell.width);
        assert!(r.right < CLIENT_WIDTH, "セルはクライアント幅へ広げない");
    }

    #[test]
    fn the_invalid_rect_of_a_row_starts_below_the_column_header() {
        // 先頭行の上端はヘッダーの下端。ヘッダーの下へ潜り込んだぶんは隠れている。
        let l = detail_layouter();
        let r = item_invalid_rect(ViewMode::List, &l, HEADER_HEIGHT, 0, None, CLIENT_WIDTH)
            .expect("行 0 は可視");
        assert_eq!(r.top, HEADER_HEIGHT);
    }

    /// グリッドの項目は行ではなくセル。**行の矩形を流用すると幅が 0 になり**、
    /// `InvalidateRect` は空矩形を黙って無視して再描画が起きない（#682 で発見）。
    #[test]
    fn the_invalid_rect_of_a_grid_cell_is_the_cell_not_the_row() {
        let l = grid_layouter();
        // 前提: 行の矩形は幅 0（列を 1 本も持たないため）。取り違えても None にはならない。
        assert_eq!(
            l.row_rect(3).expect("行モデルは位置を返し続ける").width,
            0,
            "この 0 が空矩形の正体"
        );

        let r =
            item_invalid_rect(ViewMode::Grid, &l, 0, 3, None, CLIENT_WIDTH).expect("セル 3 は可視");
        let cell = l.cell_rect(3).expect("セル 3 は可視");
        assert_eq!(r.left, cell.x);
        assert_eq!(r.right, cell.x + cell.width);
        assert_eq!(r.top, cell.y);
        assert_eq!(r.bottom, cell.y + cell.height);
        assert!(r.right > r.left, "面積を持つこと");
    }

    #[test]
    fn an_out_of_range_item_has_no_invalid_rect() {
        assert_eq!(
            item_invalid_rect(
                ViewMode::List,
                &detail_layouter(),
                HEADER_HEIGHT,
                999,
                None,
                CLIENT_WIDTH
            ),
            None
        );
        assert_eq!(
            item_invalid_rect(ViewMode::Grid, &grid_layouter(), 0, 999, None, CLIENT_WIDTH),
            None
        );
    }

    #[test]
    fn removal_focus_neighbor_picks_promoted_row() {
        // 中間の行を削除 → 同じ index に繰り上がった次の行へ。
        assert_eq!(removal_focus_neighbor(2, 5), Some(2));
        // 末尾の行を削除 → 直前の行（新しい末尾）へ。
        assert_eq!(removal_focus_neighbor(5, 5), Some(4));
        assert_eq!(removal_focus_neighbor(3, 3), Some(2));
        // 最後の 1 件を削除して空 → None。
        assert_eq!(removal_focus_neighbor(0, 0), None);
    }

    #[test]
    fn metrics_scale_with_dpi() {
        let m96 = build_metrics(96, false, None);
        assert_eq!(m96.row_height, ROW_HEIGHT);
        assert_eq!(m96.header_height, HEADER_HEIGHT);
        assert_eq!(m96.columns.len(), 4);
        let name_w = columns::default_width(columns::NAME);
        assert_eq!(m96.columns[0].width, name_w);

        let m144 = build_metrics(144, false, None); // 150%
        assert_eq!(m144.row_height, ROW_HEIGHT * 144 / 96);
        assert_eq!(m144.columns[0].width, name_w * 144 / 96);
    }

    #[test]
    fn size_column_is_right_aligned() {
        let m = build_metrics(96, false, None);
        assert_eq!(m.columns[0].column, columns::NAME);
        assert!(!m.columns[0].right_aligned);
        assert_eq!(m.columns[1].column, columns::SIZE);
        assert!(m.columns[1].right_aligned);
    }

    #[test]
    fn tree_metrics_have_no_header_and_single_name_column() {
        let m = build_tree_metrics(96);
        assert_eq!(m.header_height, 0);
        assert_eq!(m.row_height, ROW_HEIGHT);
        assert_eq!(m.indent_per_level, INDENT_PER_LEVEL);
        assert_eq!(m.columns.len(), 1);
        assert_eq!(m.columns[0].column, columns::NAME);
        assert!(!m.columns[0].right_aligned);
    }

    #[test]
    fn build_metrics_for_selects_mode() {
        assert_eq!(
            build_metrics_for(
                ViewMode::List,
                96,
                false,
                None,
                IconSize::Medium,
                TEST_LABEL_LINE_HEIGHT
            )
            .columns
            .len(),
            4
        );
        assert_eq!(
            build_metrics_for(
                ViewMode::Tree,
                96,
                false,
                None,
                IconSize::Medium,
                TEST_LABEL_LINE_HEIGHT
            )
            .header_height,
            0
        );
    }

    /// 中サイズのセル寸法（枠 96・幅 120）と、その内訳（#883 / #1624）。
    ///
    /// 幅は #535 当時のハードコード値と一致する。高さはラベル 1 行ぶんを実測値から積むので
    /// 定数にはならない——余白の合計だけをここで固定し、余白定数を触ったときに既定の見た目が
    /// 黙って動くのを防ぐ。
    #[test]
    fn medium_icon_size_keeps_the_original_grid_cell_geometry() {
        assert_eq!(IconSize::Medium.thumb_px(), 96);
        assert_eq!(IconSize::Medium.cell_width(), 120);
        // 上 8 ＋ 枠 96 ＋ 間隔 4 ＋ ラベル 1 行 ＋ 下 6。
        assert_eq!(
            IconSize::Medium.cell_height_px(96, TEST_LABEL_LINE_HEIGHT),
            114 + TEST_LABEL_LINE_HEIGHT
        );
    }

    /// セル高がラベルの行高へ 1:1 で追随する（#1624）。
    ///
    /// ここが定数（旧 `GRID_LABEL_HEIGHT = 34`）に戻ると、タイプランプやユーザー指定フォントで
    /// 行高が変わったときに枠が足りず、ラベルが下端で縦に切られる。**行高を動かした差分が
    /// そのままセル高の差分になる**ことを見るので、「34 を 38 に書き換える」類の固定値化では
    /// 通らない。DPI 側は余白だけがスケールし、実測値（すでに実 px）は倍にならない。
    #[test]
    fn grid_cell_height_follows_the_measured_line_height() {
        for size in IconSize::ALL {
            let base = size.cell_height_px(96, TEST_LABEL_LINE_HEIGHT);
            assert_eq!(
                size.cell_height_px(96, TEST_LABEL_LINE_HEIGHT + 7),
                base + 7,
                "{size:?}: 行高の増分がセル高に乗っていない"
            );
            // 144 DPI: 余白と枠は 1.5 倍、ラベルは実測値そのまま。
            let padding_96 = base - TEST_LABEL_LINE_HEIGHT;
            assert_eq!(
                size.cell_height_px(144, 28),
                padding_96 * 3 / 2 + 28,
                "{size:?}: 実測の行高を DPI で二重にスケールしている"
            );
        }
    }

    /// `IconSize::ALL` と `Ladder::STEPS` が **全 variant を漏れなく**並べている（#883）。
    ///
    /// どちらも手書きの配列なので、段を足したときに片方だけ更新すると静かに壊れる:
    /// `ALL` から漏れた段は `from_config_str` が解決できず（設定に書いても既定へ落ちる）、
    /// `STEPS` から漏れた段は `shifted` の `position` が外れて**詳細段へ飛ぶ**。列挙漏れは
    /// コンパイルエラーにならないので、下の網羅 match を経由して検出する（#712 の型）。
    #[test]
    fn every_icon_size_variant_is_listed_in_all_and_in_the_ladder() {
        for size in IconSize::ALL {
            // variant が増えたらここがコンパイルエラーになり、配列の更新漏れに気付ける。
            let expected_ladder = match size {
                IconSize::Medium => Ladder::Grid(IconSize::Medium),
                IconSize::Large => Ladder::Grid(IconSize::Large),
                IconSize::ExtraLarge => Ladder::Grid(IconSize::ExtraLarge),
            };
            assert!(
                Ladder::STEPS.contains(&expected_ladder),
                "{size:?} が Ladder::STEPS に無い（shifted が詳細段へ飛ぶ）"
            );
        }
        assert_eq!(
            Ladder::STEPS.len(),
            IconSize::ALL.len() + 1,
            "梯子は詳細段 1 つ＋全アイコンサイズ段"
        );
        // 逆向き: STEPS のグリッド段はすべて ALL に居る。
        for step in Ladder::STEPS {
            if let Ladder::Grid(size) = step {
                assert!(
                    IconSize::ALL.contains(&size),
                    "{size:?} が IconSize::ALL に無い"
                );
            }
        }
    }

    /// 段が大きくなるほど枠もセルも単調に大きくなる（#883）。
    #[test]
    fn icon_size_steps_grow_monotonically() {
        let sizes: Vec<i32> = IconSize::ALL.iter().map(|s| s.thumb_px()).collect();
        assert_eq!(sizes, vec![96, 144, 192]);
        for pair in IconSize::ALL.windows(2) {
            assert!(pair[0].cell_width() < pair[1].cell_width(), "{pair:?}");
            assert!(
                pair[0].cell_height_px(96, TEST_LABEL_LINE_HEIGHT)
                    < pair[1].cell_height_px(96, TEST_LABEL_LINE_HEIGHT),
                "{pair:?}"
            );
        }
    }

    /// config 文字列との相互変換が全段で往復し、未知の値は `None`（#883）。
    /// 未知値を既定以外へ落とすと、設定ファイルの打ち間違いが黙って別サイズになる。
    #[test]
    fn icon_size_config_strings_round_trip_and_reject_unknown() {
        for size in IconSize::ALL {
            assert_eq!(IconSize::from_config_str(size.as_config_str()), Some(size));
        }
        for unknown in ["", "small", "MEDIUM", "extra large", "96"] {
            assert_eq!(IconSize::from_config_str(unknown), None, "{unknown}");
        }
    }

    /// Ctrl+ホイールの段は 詳細 → 中 → 大 → 特大 の一直線で、両端ではクランプする（#883）。
    /// 巡回させると、特大からもう一段回したつもりが詳細へ落ちる。
    #[test]
    fn display_ladder_walks_details_to_extra_large_and_clamps() {
        let start = Ladder::of(ViewMode::List, IconSize::Medium).expect("詳細は梯子に載る");
        assert_eq!(start, Ladder::Details);
        // 上へ 1 段ずつ。
        let up1 = start.shifted(1);
        let up2 = up1.shifted(1);
        let up3 = up2.shifted(1);
        assert_eq!(up1, Ladder::Grid(IconSize::Medium));
        assert_eq!(up2, Ladder::Grid(IconSize::Large));
        assert_eq!(up3, Ladder::Grid(IconSize::ExtraLarge));
        // 両端でクランプ（＝同じ段が返るので呼び出し側は no-op と判定できる）。
        assert_eq!(up3.shifted(1), up3);
        assert_eq!(Ladder::Details.shifted(-1), Ladder::Details);
        // 下りも同じ並びを逆に辿る。
        assert_eq!(up3.shifted(-1), up2);
        assert_eq!(up1.shifted(-1), Ladder::Details);
    }

    /// ツリー（左ペイン）は段を持たない（#883）。ここが `Some` だと、ツリー上の Ctrl+ホイールが
    /// コンテンツ用の表示モード切替を起こす。
    #[test]
    fn display_ladder_excludes_the_tree_mode() {
        assert_eq!(Ladder::of(ViewMode::Tree, IconSize::Large), None);
        assert_eq!(
            Ladder::of(ViewMode::Grid, IconSize::Large),
            Some(Ladder::Grid(IconSize::Large))
        );
    }

    /// 詳細段まで下げてもアイコンサイズは失われず、上げ直すと元の段へ戻る（#883）。
    /// ここで既定へ丸めると、特大で見ていたフォルダーが 1 往復で中サイズになる。
    #[test]
    fn dropping_to_details_keeps_the_previous_icon_size() {
        let at_xl = Ladder::Grid(IconSize::ExtraLarge);
        let details = at_xl.shifted(-3);
        assert_eq!(details, Ladder::Details);
        assert_eq!(
            details.icon_size(IconSize::ExtraLarge),
            IconSize::ExtraLarge
        );
        assert_eq!(details.view_mode(), ViewMode::List);
    }

    /// グリッドの `LayoutMetrics` / `GridMetrics` が段に追従する（#883）。幾何を作る 2 経路が
    /// 別々の段を見ると、セルの当たり判定と描画がずれる。
    #[test]
    fn grid_metrics_follow_the_icon_size() {
        for size in IconSize::ALL {
            let g = grid_metrics(96, size, TEST_LABEL_LINE_HEIGHT);
            assert_eq!(g.cell_width, size.cell_width(), "{size:?}");
            assert_eq!(
                g.cell_height,
                size.cell_height_px(96, TEST_LABEL_LINE_HEIGHT),
                "{size:?}"
            );
            // 行高（ホイールのフォールバック用）はセル高に一致する。
            assert_eq!(
                build_grid_metrics(96, size, TEST_LABEL_LINE_HEIGHT).row_height,
                size.cell_height_px(96, TEST_LABEL_LINE_HEIGHT),
                "{size:?}"
            );
            // ラベルの行高も 2 経路で同じ値を見る（片方だけ旧値を見ると当たり判定がずれる）。
            assert_eq!(
                grid_metrics(96, size, TEST_LABEL_LINE_HEIGHT + 5).cell_height,
                g.cell_height + 5,
                "{size:?}: GridMetrics が行高に追随していない"
            );
        }
        // DPI スケールも段に比例する（200% で倍）。
        assert_eq!(
            grid_metrics(192, IconSize::Large, TEST_LABEL_LINE_HEIGHT).cell_width,
            IconSize::Large.cell_width() * 2
        );
    }

    #[test]
    fn build_metrics_appends_location_column_when_requested() {
        // 検索結果表示（#653）: 場所列を末尾（更新日時の後）に追加する。
        let m = build_metrics(96, true, None);
        assert_eq!(m.columns.len(), 5);
        assert_eq!(m.columns[3].column, columns::MODIFIED);
        assert_eq!(m.columns[4].column, columns::LOCATION);
        assert!(!m.columns[4].right_aligned);
        // 場所列なしは従来どおり 4 列。
        assert_eq!(build_metrics(96, false, None).columns.len(), 4);
    }

    #[test]
    fn build_metrics_filters_to_visible_columns() {
        // #836: 可視集合で基本列を取捨する。Name/Modified のみ指定 → 正準順で 2 列。
        let m = build_metrics(96, false, Some(&[columns::MODIFIED, columns::NAME]));
        assert_eq!(m.columns.len(), 2);
        assert_eq!(m.columns[0].column, columns::NAME, "Name は先頭・正準順");
        assert_eq!(m.columns[1].column, columns::MODIFIED);
    }

    #[test]
    fn build_metrics_forces_name_column_even_if_omitted() {
        // Name を含まない集合でも Name は必須で残る（列ゼロを防ぐ）。
        let m = build_metrics(96, false, Some(&[columns::SIZE]));
        assert_eq!(m.columns[0].column, columns::NAME);
        assert_eq!(m.columns[1].column, columns::SIZE);
        assert_eq!(m.columns.len(), 2);
        // 空集合でも最低 Name 1 列。
        let empty = build_metrics(96, false, Some(&[]));
        assert_eq!(empty.columns.len(), 1);
        assert_eq!(empty.columns[0].column, columns::NAME);
    }

    #[test]
    fn build_metrics_visible_columns_keeps_location_when_searching() {
        // 可視集合（Name のみ）でも検索の場所列（#653）は別軸として末尾に付く。
        let m = build_metrics(96, true, Some(&[columns::NAME]));
        assert_eq!(m.columns.len(), 2);
        assert_eq!(m.columns[0].column, columns::NAME);
        assert_eq!(m.columns[1].column, columns::LOCATION);
    }

    #[test]
    fn normalize_visible_columns_dedups_and_orders() {
        // 重複除去・正準順・Location 除外・Name 必須。
        assert_eq!(
            normalize_visible_columns(Some(&[
                columns::MODIFIED,
                columns::MODIFIED,
                columns::NAME,
                columns::LOCATION,
            ])),
            vec![columns::NAME, columns::MODIFIED],
        );
    }

    /// 未設定（`None`）は既定表示の列であって「トグル可能な列すべて」ではない（#1105）。
    /// ここを取り違えると、既定非表示にしたはずの「状態」列が全フォルダーで出てしまい、
    /// 可視アイテムごとのシェル I/O が常時走る。
    #[test]
    fn normalize_visible_columns_defaults_exclude_status() {
        assert_eq!(normalize_visible_columns(None), default_visible_columns());
        assert!(!normalize_visible_columns(None).contains(&columns::STATUS));
        assert!(base_columns().contains(&columns::STATUS));
    }

    /// 既定非表示の列もユーザーが選べば正準順の位置に出る（#1105）。`None` の既定集合を
    /// 走査元に使うと、選んでも一生出てこない。
    #[test]
    fn normalize_visible_columns_accepts_non_default_columns() {
        assert_eq!(
            normalize_visible_columns(Some(&[columns::STATUS, columns::SIZE])),
            vec![columns::NAME, columns::SIZE, columns::STATUS],
        );
    }

    /// サイドテーブルに載せた値は列種別に関わらず勝つ（#1105 / #39）。「状態」列は解決値、
    /// サイズ列はフォルダーサイズ計算が求めた値で、どちらも行データからは出せない。
    #[test]
    fn effective_cell_text_prefers_the_side_table_for_any_column() {
        let roles = crate::application::item_model::ItemRoles {
            name: "sub".into(),
            size_text: " <dir>".into(),
            ..Default::default()
        };
        let overrides = HashMap::from([
            (
                (7usize, columns::STATUS),
                CellOverride {
                    text: "オンライン時に使用可能".to_string(),
                    stale: false,
                },
            ),
            // フォルダーサイズ計算（#39）が求めた値。行データは ` <dir>` のままなので、
            // ここが行データ優先だと計算結果は一生表示されない。
            (
                (7usize, columns::SIZE),
                CellOverride {
                    text: "999".to_string(),
                    stale: false,
                },
            ),
        ]);
        assert_eq!(
            effective_cell_text(&overrides, Some(7), columns::STATUS, &roles),
            "オンライン時に使用可能"
        );
        assert_eq!(
            effective_cell_text(&overrides, Some(7), columns::SIZE, &roles),
            "999"
        );
    }

    /// 上書きが無い従来列は行データから引く（#39 で上書きを許した後も既定は変わらない）。
    /// 別の行（安定 ID 違い）の上書きに引きずられないことも押さえる。
    #[test]
    fn effective_cell_text_falls_back_to_row_data_without_an_override() {
        let roles = crate::application::item_model::ItemRoles {
            name: "a.txt".into(),
            size_text: "1,234".into(),
            ..Default::default()
        };
        let overrides = HashMap::from([(
            (7usize, columns::SIZE),
            CellOverride {
                text: "999".to_string(),
                stale: false,
            },
        )]);
        assert_eq!(
            effective_cell_text(&overrides, Some(8), columns::SIZE, &roles),
            "1,234",
            "別の行の上書きを引いてはならない"
        );
        assert_eq!(
            effective_cell_text(&HashMap::new(), Some(7), columns::SIZE, &roles),
            "1,234"
        );
    }

    /// 未解決（エントリ無し）と安定 ID を引けないビューは空セル（#1105）。仮の文字列を出すと
    /// 「同期していない」と読めてしまうため、解決前は無表示にする。
    #[test]
    fn effective_cell_text_is_blank_until_resolved() {
        let roles = crate::application::item_model::ItemRoles {
            name: "a.txt".into(),
            ..Default::default()
        };
        let empty: HashMap<(usize, ColumnId), CellOverride> = HashMap::new();
        assert_eq!(
            effective_cell_text(&empty, Some(7), columns::STATUS, &roles),
            ""
        );
        let overrides = HashMap::from([(
            (7usize, columns::STATUS),
            CellOverride {
                text: "x".to_string(),
                stale: false,
            },
        )]);
        assert_eq!(
            effective_cell_text(&overrides, None, columns::STATUS, &roles),
            ""
        );
    }

    /// キャッシュ由来（`stale: true`）の上書きも文字列としては普通に勝つ——`stale` は描画色
    /// だけに効き、`effective_cell_text` の返す文字列そのものは変えない。薄い色でも文字は
    /// 正しく見えないと意味が無い。
    #[test]
    fn effective_cell_text_returns_stale_text_normally() {
        let roles = crate::application::item_model::ItemRoles {
            name: "sub".into(),
            size_text: " <dir>".into(),
            ..Default::default()
        };
        let overrides = HashMap::from([(
            (7usize, columns::SIZE),
            CellOverride {
                text: "≈999".to_string(),
                stale: true,
            },
        )]);
        assert_eq!(
            effective_cell_text(&overrides, Some(7), columns::SIZE, &roles),
            "≈999"
        );
        assert!(is_cell_override_stale(&overrides, Some(7), columns::SIZE));
        assert!(
            !is_cell_override_stale(&overrides, Some(7), columns::STATUS),
            "別の列は stale であってはならない"
        );
        assert!(
            !is_cell_override_stale(&HashMap::new(), Some(7), columns::SIZE),
            "上書きが無ければ stale ではない"
        );
    }

    // ============================================================
    // 列幅ドラッグ変更 / 永続化（#834）
    // ============================================================

    #[test]
    fn apply_width_overrides_scales_and_clamps() {
        // 列は本番同様に対象 DPI（144=150%）で生成し、同 DPI で上書きを適用する。
        let mut cols = build_metrics(144, false, None).columns;
        let overrides = HashMap::from([
            (columns::NAME, 320),
            (columns::SIZE, 5), // 最小幅未満 → COL_MIN_WIDTH へクランプ
        ]);
        apply_width_overrides(&mut cols, &overrides, 144);
        assert_eq!(cols[0].width, 320 * 144 / 96); // name（論理320→device）
        assert_eq!(cols[1].width, COL_MIN_WIDTH * 144 / 96); // size クランプ後
        // 未指定列（type/modified）は既定のまま（DPI スケール済み・レジストリ既定幅）。
        assert_eq!(
            cols[2].width,
            columns::default_width(columns::TYPE) * 144 / 96
        );
        assert_eq!(
            cols[3].width,
            columns::default_width(columns::MODIFIED) * 144 / 96
        );
    }

    /// 名前列の下限は他の列より広く、保存値がそれを割っていれば引き上げる（#1911）。
    ///
    /// 名前列を [`COL_MIN_WIDTH`] まで縮めた config は**この修正より前に実際に保存できた**ので、
    /// 復元経路（`apply_saved_column_widths` → ここ）が入口として残る。
    #[test]
    fn apply_width_overrides_raises_the_name_column_to_its_own_minimum() {
        // 期待値は `col_min_width` から引かず**実測の内訳で書く**（引くと、下限の実装ごと
        // 壊れても等式が付いてきて緑のままになる）。96: 4+41+40 / 144: 4+55+60。
        for (dpi, expected) in [(96u32, 85), (144u32, 119)] {
            let mut cols = build_metrics(dpi, false, None).columns;
            let overrides = HashMap::from([(columns::NAME, COL_MIN_WIDTH), (columns::SIZE, 5)]);
            apply_width_overrides(&mut cols, &overrides, dpi);
            assert_eq!(
                cols[0].width, expected,
                "dpi={dpi}: 名前列が汎用の下限のまま残った"
            );
            // 他の列は従来どおり COL_MIN_WIDTH（名前列だけを特別扱いしている）。
            assert_eq!(cols[1].width, COL_MIN_WIDTH * dpi as i32 / 96);
        }
    }

    /// 列ごとの下限（#1911）。名前列だけが固定分＋最小テキスト幅ぶん広い。
    #[test]
    fn col_min_width_is_wider_for_the_name_column() {
        // 96 DPI: 4(padding) + 41(checkbox/icon まわりの固定分) + 40(最小テキスト幅)。
        assert_eq!(col_min_width(columns::NAME, 96), 85);
        assert_eq!(col_min_width(columns::SIZE, 96), COL_MIN_WIDTH);
        // 144 DPI: 固定分は DPI に比例しない CELL_PADDING を含むので単純な 1.5 倍にはならない。
        assert_eq!(col_min_width(columns::NAME, 144), 4 + 55 + 60);
        assert_eq!(col_min_width(columns::SIZE, 144), COL_MIN_WIDTH * 144 / 96);
        // どの列・どの DPI でも 1px 以上（`clamp_width` の min > max パニックを避ける前提）。
        for dpi in [96u32, 120, 144, 192] {
            for col in [columns::NAME, columns::SIZE, columns::MODIFIED] {
                assert!(col_min_width(col, dpi) >= 1, "col={col:?} dpi={dpi}");
            }
        }
    }

    #[test]
    fn apply_width_overrides_empty_is_noop() {
        let mut cols = build_metrics(96, false, None).columns;
        let before = cols.clone();
        apply_width_overrides(&mut cols, &HashMap::new(), 192);
        assert_eq!(cols, before);
    }

    #[test]
    fn resize_hit_detects_column_boundaries() {
        // 96dpi・4列（name240 size100 type120 modified152）。右端は 240/340/460/612。
        let cols = build_metrics(96, false, None).columns;
        let header_h = 28;
        // name 右端 240 ちょうど・±grip(5) 内。
        assert_eq!(resize_hit(&cols, header_h, 96, 240, 5), Some(0));
        assert_eq!(resize_hit(&cols, header_h, 96, 236, 5), Some(0)); // 左側から
        assert_eq!(resize_hit(&cols, header_h, 96, 245, 5), Some(0)); // 右側から
        // size 右端 340。
        assert_eq!(resize_hit(&cols, header_h, 96, 340, 5), Some(1));
        // 境界から離れた列中央（120）はヒットしない。
        assert_eq!(resize_hit(&cols, header_h, 96, 120, 5), None);
        // ヘッダー帯の外（y >= header_h）はヒットしない。
        assert_eq!(resize_hit(&cols, header_h, 96, 240, header_h), None);
        // ヘッダー無し（Tree/Grid）はヒットしない。
        assert_eq!(resize_hit(&cols, 0, 96, 240, 0), None);
        assert_eq!(resize_hit(&[], header_h, 96, 0, 5), None);
    }

    #[test]
    fn logical_width_delogicalizes_and_clamps() {
        // device px → 96dpi 論理 px（240*144/96=360 → 360*96/144=240）。
        let name_w = columns::default_width(columns::NAME);
        let size_w = columns::default_width(columns::SIZE);
        assert_eq!(logical_width(name_w * 144 / 96, 144), name_w);
        assert_eq!(logical_width(size_w * 144 / 96, 144), size_w);
        // 等倍 DPI はそのまま。
        assert_eq!(logical_width(200, 96), 200);
        // 最小幅未満はクランプ。
        assert_eq!(logical_width(10, 96), COL_MIN_WIDTH);
    }

    #[test]
    fn cell_text_maps_each_column() {
        let roles = crate::application::item_model::ItemRoles {
            name: "a.txt".into(),
            size_text: "1,234".into(),
            type_text: "TXT".into(),
            modified_text: "2026/05/30 12:00".into(),
            location_text: "reports\\2024".into(),
            icon: IconRef::default(),
            is_dir: false,
            level: 0,
            expandable: false,
            expanded: false,
            ..Default::default()
        };
        assert_eq!(cell_text(columns::NAME, &roles), "a.txt");
        assert_eq!(cell_text(columns::SIZE, &roles), "1,234");
        assert_eq!(cell_text(columns::TYPE, &roles), "TXT");
        assert_eq!(cell_text(columns::MODIFIED, &roles), "2026/05/30 12:00");
        assert_eq!(cell_text(columns::LOCATION, &roles), "reports\\2024");
    }

    /// #1987: 名前列だけ双方向制御文字を開く。他の列は素通り。
    ///
    /// 他の列まで通すと「場所」列（検索結果の相対パス）や非同期解決の値まで書き換わる。
    /// 反転の被害を受けるのは**拡張子を持つ名前**で、そこだけを狙って開く。
    #[test]
    fn only_the_name_column_opens_bidi_controls() {
        let roles = crate::application::item_model::ItemRoles {
            name: "photo\u{202E}gnp.exe".into(),
            location_text: "reports\u{202E}\\2024".into(),
            ..Default::default()
        };
        assert_eq!(cell_text(columns::NAME, &roles), "photo<U+202E>gnp.exe");
        assert_eq!(
            cell_text(columns::LOCATION, &roles),
            "reports\u{202E}\\2024"
        );
    }

    /// #1987: 描く側（`draw_name_text` / グリッドのラベル）と測る側（`autofit`）が
    /// **同じ綴り**を見ていること。
    ///
    /// 両方とも [`display_name`] を通す形にしてあるが、`effective_cell_text` は列幅の
    /// オートフィットが 1 周して集める口でもある。ここが素の名前を返すと、開いたぶん広がった
    /// 文字列に列幅が足りず、名前の末尾——**本当の拡張子**——が `DT_END_ELLIPSIS` に食われる。
    #[test]
    fn the_width_measured_matches_the_name_drawn() {
        let roles = crate::application::item_model::ItemRoles {
            name: "photo\u{202E}gnp.exe".into(),
            ..Default::default()
        };
        let no_overrides = HashMap::new();
        let drawn = display_name(&roles);
        let measured = effective_cell_text(&no_overrides, Some(1), columns::NAME, &roles);
        assert_eq!(drawn, measured);
        assert!(drawn.len() > roles.name.len(), "開いたぶん長くなっていない");
    }

    /// #1987: 無害化するのは**表示だけ**で、`ItemRoles::name` はそのまま残る。
    ///
    /// ここが崩れると F2（`inline_edit` は `roles.name` を `EDIT` の初期値と
    /// `state.inline.original` にする）で開いた名前をそのまま確定した瞬間に、ファイルが
    /// `photo<U+202E>gnp.exe` という**実在しない綴りの別名**になる。
    #[test]
    fn display_name_never_writes_back_into_the_roles() {
        let roles = crate::application::item_model::ItemRoles {
            name: "photo\u{202E}gnp.exe".into(),
            ..Default::default()
        };
        let shown = display_name(&roles).into_owned();
        assert_ne!(shown, roles.name);
        assert_eq!(roles.name, "photo\u{202E}gnp.exe", "実名が書き換わっている");
    }

    /// #1987: グループ見出しも名前由来なので開く。
    ///
    /// 頭文字グループ（`SortRole::Name`）は制御文字が `is_alphanumeric` に当たらず記号
    /// バケット（ラベル無し）へ落ちるので出てこないが、**種別グループのラベルは拡張子
    /// そのもの**で、`a.tx\u{202E}t` のような名前がそのまま見出しへ届く。
    #[test]
    fn group_headers_open_bidi_controls() {
        let span = GroupSpan {
            key: crate::application::item_model::GroupKey {
                order: 1,
                text: String::new(),
            },
            label: "tx\u{202E}t".to_string(),
            total: 1,
            collapsed: false,
        };
        assert!(
            group_header_text(&span).starts_with("tx<U+202E>t"),
            "{}",
            group_header_text(&span)
        );
    }

    #[test]
    fn effective_icon_prefers_override() {
        let mut overrides = HashMap::new();
        let placeholder = IconRef::plain(7);
        // 未解決はモデルの仮アイコンを使う（仮アイコンはオーバーレイを持たない）。
        assert_eq!(effective_icon(&overrides, 3, placeholder), placeholder);
        // 解決済みは override を使う。シェルのオーバーレイ索引（#898）も一緒に運ばれる。
        let resolved = IconRef {
            index: 42,
            overlay: 2,
        };
        overrides.insert(3, resolved);
        assert_eq!(effective_icon(&overrides, 3, placeholder), resolved);
        // 別 index には影響しない。
        assert_eq!(effective_icon(&overrides, 4, placeholder), placeholder);
    }

    #[test]
    fn wheel_scrolls_up_on_positive_delta() {
        // 奥へ 1 ノッチ（+120）→ 上方向＝オフセット減。
        assert_eq!(wheel_offset_delta(120, 20), -(20 * WHEEL_ROWS_PER_NOTCH));
        // 手前へ 1 ノッチ（-120）→ 下方向＝オフセット増。
        assert_eq!(wheel_offset_delta(-120, 20), 20 * WHEEL_ROWS_PER_NOTCH);
    }

    /// ツリーの修飾キークリック（#1468）が「どこで開くか」へ落ちる対応。
    ///
    /// `wnd_proc` の中では測れない（メッセージを組み立ててウィンドウへ流す必要がある）ため、
    /// 押下状態 → 意図の写像だけを純関数として切り出してある。**両方向を測る**——`Ctrl` と
    /// `Alt` が入れ替わっていないこと、修飾キー無しで横取りしないこと、曖昧な組み合わせで
    /// どちらかに倒れないこと。
    #[test]
    fn modifier_click_maps_ctrl_to_the_other_pane_and_alt_to_a_new_tab() {
        assert_eq!(
            modifier_click_action(true, false),
            Some(ModifierClickAction::OtherPane),
            "Ctrl 単独はもう一方のペイン"
        );
        assert_eq!(
            modifier_click_action(false, true),
            Some(ModifierClickAction::BackgroundTab),
            "Alt 単独はバックグラウンドの新規タブ"
        );
    }

    /// 修飾キーが無い／曖昧なときは横取りしない。ここが `Some` になると、ただのクリックが
    /// ナビゲートせず選択も動かない（＝ツリーが反応しなくなる）。
    #[test]
    fn modifier_click_does_not_hijack_a_plain_or_ambiguous_click() {
        assert_eq!(modifier_click_action(false, false), None, "修飾キー無し");
        assert_eq!(
            modifier_click_action(true, true),
            None,
            "Ctrl と Alt の同時押しはどちらにも倒さない"
        );
    }

    /// #1978: `set_model` は**新しいモデル**で `Layouter` を組み直す。
    ///
    /// `Layouter` の件数とグループ構成は「描く行・スクロール範囲・当たり判定」の単一の材料で、
    /// [`sync_model_layout`] は引数ではなく `state.model` を読む。差し替えより前に同期すると
    /// 入るのは 1 世代前の件数で、`set_model` の中でそれを直す経路は無い——`WM_SIZE` も
    /// `update_scrollbar` も `ensure_visible` も件数を触らないので、次に誰かがモデルを触るまで
    /// 旧件数のまま残る。実アプリで数字が合って見えるのは**ストリーミング列挙（#533）に限った
    /// 偶然の収束**——同じ列挙で `set_model` が 2 回呼ばれ、2 回目（完了時）が 1 回目（初回
    /// バッチ）のモデル＝同じ件数を読むだけ。2 回目が無い単発の差し替え（非アクティブタブへの
    /// 反映など）では、読むのは**遷移元フォルダー**のモデルになる。
    ///
    /// **件数が増える向きを必ず測る。** 減る向き（100 → 3 件）は「多めに描こうとする」だけで
    /// 行が消えないため見落としやすいが、増える向き（3 → 50 件）では **50 件のうち 3 行しか
    /// 到達できない**（実測: `content_height` が 3 行ぶんの 90px のまま）。
    ///
    /// 実ウィンドウで測るのは、スクロール範囲が `update_scrollbar` → `SetScrollInfo` という
    /// 本番の経路を通ってはじめて外から読めるため。
    #[test]
    fn set_model_lays_out_the_new_model_not_the_previous_one() {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use std::path::PathBuf;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetScrollInfo, SB_VERT, SCROLLINFO, SIF_RANGE,
            WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::{PCWSTR, w};

        let items = |n: usize| -> Vec<FileItem> {
            (0..n)
                .map(|i| {
                    FileItem::new(
                        format!("item{i:04}"),
                        PathBuf::from(format!(r"C:\item{i:04}")),
                        FileType::File,
                        0,
                        None,
                        0,
                    )
                })
                .collect()
        };

        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                // ビューは 800x600 で作られる。全モニターの外へ置いて実機の表示を邪魔しない。
                WS_POPUP | WS_CLIPCHILDREN | WS_VISIBLE,
                -30000,
                -30000,
                1000,
                800,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");

        // スクロール範囲（`update_scrollbar` が入れた `Layouter::content_height`）と可視範囲。
        let probe = || {
            let mut si = SCROLLINFO {
                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                fMask: SIF_RANGE,
                ..Default::default()
            };
            let _ = unsafe { GetScrollInfo(view.handle, SB_VERT, &mut si) };
            (si.nMax, view.viewport_range().end)
        };

        // 1 行ぶんの高さ（DPI で変わる）。**`Layouter` ではなく `LayoutMetrics` から採る**——
        // 「1 件のモデルを入れて測る」と、旧モデル基準で組む実装では 0 になり、以降の比較が
        // すべて `0 == 0` で通ってしまう。
        let row_h = {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            state.metrics.row_height
        };

        view.set_model(Box::new(FileItemModel::new(items(100))));
        let (range_100, _) = probe();
        // 件数が減る向き。
        view.set_model(Box::new(FileItemModel::new(items(3))));
        let (range_3, visible_3) = probe();
        // 件数が増える向き（旧件数のままだと 3 行しか到達できない）。
        view.set_model(Box::new(FileItemModel::new(items(50))));
        let (range_50, visible_50) = probe();

        // **件数が同じでもグループ行構成（#880）は 1 世代ずれる。** 見出し行は可視 index 空間を
        // 変えるので、ここが旧モデル由来のままだと「クリックした行と選択される行が 1 つずれる」。
        // 行数の比較だけでは、件数を先に入れてグループ構成だけ後追いになる形を素通りさせる。
        let grouped = || {
            let mut model = FileItemModel::new(vec![
                FileItem::new(
                    "alpha.txt".to_string(),
                    PathBuf::from(r"C:\alpha.txt"),
                    FileType::File,
                    0,
                    None,
                    0,
                ),
                FileItem::new(
                    "bravo.txt".to_string(),
                    PathBuf::from(r"C:\bravo.txt"),
                    FileType::File,
                    0,
                    None,
                    0,
                ),
                FileItem::new(
                    "charlie.txt".to_string(),
                    PathBuf::from(r"C:\charlie.txt"),
                    FileType::File,
                    0,
                    None,
                    0,
                ),
            ]);
            // 頭文字バケット（#880）なので 3 件が 3 グループへ分かれる＝見出し 3 行。
            model.set_group_role(Some(SortRole::Name));
            model
        };
        view.set_model(Box::new(FileItemModel::new(items(3))));
        let (flat_3, _) = probe();
        view.set_model(Box::new(grouped()));
        let (grouped_3, _) = probe();
        view.set_model(Box::new(FileItemModel::new(items(3))));
        let (flat_again, _) = probe();

        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(row_h > 0, "前提が崩れている: `LayoutMetrics` の行高が 0");
        assert_eq!(
            range_100,
            100 * row_h,
            "1 件目の一覧の件数が残っている（新しいモデルで組み直していない、#1978）"
        );
        assert_eq!(
            range_3,
            3 * row_h,
            "100 件ぶんのスクロール範囲が残っている（#1978）"
        );
        assert_eq!(
            visible_3, 3,
            "可視範囲が旧件数基準のまま＝当たり判定が実在しない行を返す（#1978）"
        );
        assert_eq!(
            range_50,
            50 * row_h,
            "3 件ぶんのスクロール範囲しか無い＝50 件のうち 3 行にしか到達できない（#1978）"
        );
        assert!(
            visible_50 > 3,
            "可視範囲が 3 件のままで、増えた行が 1 つも描かれない（#1978）: end={visible_50}"
        );
        assert_eq!(
            flat_3,
            3 * row_h,
            "前提が崩れている: グループ無しの 3 件が 3 行ぶんになっていない"
        );
        assert!(
            grouped_3 > flat_3,
            "グループ見出し 3 行が入っていない＝旧モデルの行構成のまま（#1978）: grouped={grouped_3} flat={flat_3}"
        );
        assert_eq!(
            flat_again, flat_3,
            "グループ無しへ戻したのに見出し行が残っている（#1978）"
        );
    }
}
