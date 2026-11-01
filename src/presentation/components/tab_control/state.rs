use super::scroll::{ScrollDir, StripGeometry};
use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::TabColors;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

pub(crate) struct TabItem {
    pub(crate) caption: String,
    pub(crate) icon: Option<HICON>,
    /// Whether this tab is listing a directory (#679). While set, the spinner is drawn instead of
    /// the icon. The value comes from `Tab::in_flight_listing` (#533) and is pushed in by
    /// [`set_tab_loading`](crate::presentation::components::specs::TabControlOperation::set_tab_loading).
    ///
    /// It is kept **on the item, not by index**, because it should move together with
    /// [`items`](TabState::items) when tabs are added, removed or reordered (#901). Kept in a
    /// separate Vec, the same following would have to be written on every `move_tab`.
    pub(crate) loading: bool,
    /// Display state of the tab lock (#1395). It is kept **on the item** for the same reason as
    /// `loading` — in a separate Vec, the following would have to be written on every insertion,
    /// removal and reorder. The value comes from `Tab::attrs.locked` and is pushed in by
    /// [`set_tab_locked`](crate::presentation::components::specs::TabControlOperation::set_tab_locked).
    pub(crate) locked: bool,
    /// Color coding of the tab (#1437). It is kept **on the item** for the same reason as
    /// `locked` — in a separate Vec, the following would have to be written on every insertion,
    /// removal and reorder. The value comes from `TabDecorationManager` (the key is the canonical
    /// URL of the path the tab has open) and is pushed in by
    /// [`set_tab_color`](crate::presentation::components::specs::TabControlOperation::set_tab_color).
    pub(crate) color: Option<crate::domain::tag::TagColor>,
}

/// What can be hovered on the tab bar (#682). Only the × button is tracked separately, by
/// [`TabState::close_hover`] (because it is hovered at the same time as the tab body).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabHoverTarget {
    /// The tab body at display order `index`.
    Tab(usize),
    /// The new-tab (+) button (#679).
    NewTab,
    /// The chevron for horizontal scrolling (#1257).
    Scroll(ScrollDir),
}

pub(crate) struct TabLayout {
    pub(crate) tab_rect: RECT,
    pub(crate) icon_rect: RECT,
    pub(crate) text_rect: RECT,
    pub(crate) close_btn_rect: RECT,
}

/// A drag reorder in progress (#901).
///
/// It starts "when the mouse moves over a tab by more than `SM_CXDRAG`/`SM_CYDRAG` with the left
/// button held down". While in progress, [`layouts`](TabState::layouts) is not rebuilt; only the
/// grabbed tab is translated at drawing time.
pub(crate) struct TabDrag {
    /// Display-order index of the grabbed tab.
    pub(crate) index: usize,
    /// Holds the cursor x at the time of the grab in **tab strip coordinates** (client coordinates
    /// + the [`scroll_x`](TabState::scroll_x) at that moment). The amount of movement is the
    /// difference from this.
    ///
    /// In plain client coordinates, when the tab bar is scrolled at the edge (#1257) the grabbed
    /// tab would be left behind by the pointer — the layout shifts left by the scroll amount while
    /// the difference does not change. In tab strip coordinates the scroll adds straight into the
    /// difference, cancels out the layout shift and keeps the tab under the pointer.
    pub(crate) origin_x: i32,
    /// The current amount of movement (the raw difference before rounding; fitting it within the
    /// window is handled by [`clamp_offset`](super::drag::clamp_offset)).
    pub(crate) dx: i32,
    /// The most recent cursor x (client coordinates). The scrolling at the edge (#1257) advances
    /// on `WM_TIMER`, so the position is needed even while the pointer stays still.
    pub(crate) pointer_x: i32,
    /// When the pointer is over the **tab bar of the opposite pane**, that tab bar and the drop
    /// target (#1417).
    ///
    /// While set, a move across panes is in progress rather than a reorder, so edge scrolling
    /// (#1257) stops and the grabbed tab is drawn back at its original position (so the drop
    /// target does not appear to be inside its own tab bar). On every path where the tab bar
    /// changes, the pointer leaves, or the drag ends,
    /// [`NFTB_TAB_DRAG_LEAVE`](super::NFTB_TAB_DRAG_LEAVE) is sent to the other tab bar to make it
    /// dismiss the marker.
    pub(crate) cross: Option<CrossDrag>,
    /// Whether the pointer is over the **drop target for splitting into 2 panes at the right edge
    /// of the list** (#1497).
    ///
    /// The value the parent (main window) answered with `AppMessage::TabSplitHover`; while set, the
    /// parent shows the extent of the new pane with a marker (`split_drop_overlay`). The marker is
    /// removed on every path where the drag ends (`event_handler::abandon_cross_drag`).
    pub(crate) split: bool,
}

impl TabDrag {
    /// Whether the tab is currently being carried out of its own tab bar (the opposite pane's tab
    /// bar #1417, the right edge of the list #1497).
    ///
    /// While carried out it is not a reorder, so edge scrolling (#1257) stops and the grabbed tab
    /// is drawn back at its original position (so the drop target does not appear to be in its
    /// own tab bar).
    pub(crate) fn is_carried_out(&self) -> bool {
        self.cross.is_some() || self.split
    }
}

/// The counterpart of a tab drag across panes (#1417). See [`TabDrag::cross`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CrossDrag {
    /// The tab bar of the opposite pane under the pointer.
    pub(crate) bar: windows::Win32::Foundation::HWND,
    /// The drop target that tab bar answered with.
    pub(crate) target: TabDropTarget,
}

/// The destination of a tab dropped across panes (#1417).
///
/// The other tab bar answers from its own hit test
/// ([`NFTB_TAB_DRAG_OVER`](super::NFTB_TAB_DRAG_OVER)). Over the + button (#679) it is a
/// duplicate; anywhere else on the tab bar it is a move (the same rule as One Commander).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabDropTarget {
    /// Insert at display index `0..=len` of the other tab bar (move).
    Slot(usize),
    /// Over the + button of the other tab bar (duplicate).
    NewTab,
}

/// State of the tab bar referenced from `wnd_proc`.
/// It is allocated on the heap as a `Box<TabState>`, and the raw pointer is stored in
/// `GWLP_USERDATA`.
pub(crate) struct TabState {
    pub(crate) items: Vec<TabItem>,
    pub(crate) layouts: Vec<TabLayout>,
    pub(crate) selected_index: Option<usize>,
    /// What is currently hovered on the tab bar (tab body / + button / chevron), and the fade in
    /// and out of it (#682). The three are geometrically exclusive
    /// ([`tab_at`](super::event_handler::tab_at) avoids the attachments), so they can be merged
    /// into one.
    pub(crate) hover: WindowHoverFade<TabHoverTarget>,
    /// Hover and fade of the × button (#682).
    ///
    /// It is separate from [`hover`](Self::hover) because the × sits inside the tab body and is
    /// **hovered at the same time**. Mixed into a single tracker, the surface of the tab body would
    /// vanish the moment the pointer enters the ×.
    pub(crate) close_hover: WindowHoverFade<usize>,
    pub(crate) pressed_tab_index: Option<usize>,
    /// Position where the left button was pressed (#901). Used only for the threshold check that
    /// starts a drag.
    pub(crate) press_origin: Option<POINT>,
    /// The drag reorder in progress (#901).
    pub(crate) drag: Option<TabDrag>,
    /// Width of the tab bar (client coordinates, #679). Updated on `WM_SIZE`.
    ///
    /// The position of the new-tab (+) button depends not only on the last tab but also on the
    /// **right end of the tab bar** (it is pinned to the right end when it would stick out), so it
    /// is held here so that drawing and input can read the same value. Tab width compression
    /// (#1255) also uses this as the space to fit into, so after updating it, rebuild the layout
    /// with [`layout::recompute`](super::layout::recompute).
    pub(crate) client_width: i32,
    /// Amount the tab strip has been scrolled to the left (#1257). 0 is the start.
    ///
    /// It is **baked into** [`layouts`](Self::layouts), so whoever reads the rectangles does not
    /// need to add it. The only entry point that rewrites it is
    /// [`scroll::set_scroll`](super::scroll::set_scroll).
    pub(crate) scroll_x: i32,
    /// The range in which tabs are shown and the upper limit of the scroll amount (#1257).
    /// Rebuilt by [`layout::recompute`](super::layout::recompute).
    pub(crate) geometry: StripGeometry,
    /// Whether a horizontal-scroll chevron is being pressed (#1257). As with the + button, it
    /// fires only when released over the button that was pressed.
    pub(crate) pressed_scroll: Option<ScrollDir>,
    /// Remainder of the wheel (#1257). Accumulates rotation below `WHEEL_DELTA` from
    /// high-resolution wheels.
    pub(crate) wheel_accum: i32,
    /// Whether a `SetTimer` is set for edge scrolling during a drag (#1257).
    pub(crate) drag_scroll_timer: bool,
    /// Over which tab a file drag is currently dwelling (#1498). Updated on `NFTB_DRAG_OVER`, and
    /// the auto-switch timer is re-armed **only when it changes** (while it stays on the same tab,
    /// the count continues).
    ///
    /// The selected tab is not a target
    /// ([`hover_switch_target`](super::event_handler::hover_switch_target)), so once switched it
    /// never fires again at the same position = it also serves as a brake on repeated firing.
    pub(crate) drag_hover_tab: Option<usize>,
    /// Whether a `SetTimer` is set for the auto-switch (#1498).
    pub(crate) drag_switch_timer: bool,
    /// The dwelling position (client coordinates of the tab bar, #1498). Updated on every
    /// `NFTB_DRAG_OVER`.
    ///
    /// **The layout can move after the timer is set** (caption updates, resizes and DPI changes do
    /// not add or remove tabs, so they do not pass through `forget_press`). With the pointer still,
    /// the next `DragOver` does not come either, so holding only the index would **switch to a tab
    /// that is not under the cursor**. At firing time this point is looked up again to check
    /// ([`take_drag_switch_message`]).
    ///
    /// [`take_drag_switch_message`]: super::event_handler::take_drag_switch_message
    pub(crate) drag_hover_pt: POINT,
    /// Whether the new-tab (+) button is being pressed (#679). It fires only when released over the
    /// button that was pressed.
    pub(crate) pressed_new_tab: bool,
    /// The tab targeted by the open right-click menu (#1734).
    ///
    /// **It exists only to make the base of the destructive items (close others / left / right)
    /// visible.** The menu takes the pressed tab as its target but is designed not to select or
    /// activate it, so without this there is no way on screen to check "which tab the close is
    /// relative to" — the pointer hover disappears the moment the popup takes the capture.
    ///
    /// It is set right before the menu opens and cleared right after it closes (one round trip of
    /// [`MainWindowActions`]). It is a state separate from the selection so that the tab on display
    /// is not moved.
    ///
    /// [`MainWindowActions`]: crate::presentation::windows::main_window_actions::MainWindowActions
    pub(crate) menu_target: Option<usize>,
    /// Marker for the drop target of a tab carried from the opposite pane (#1417). Set on
    /// `NFTB_TAB_DRAG_OVER` and cleared on `NFTB_TAB_DRAG_LEAVE`. For a slot it draws a vertical
    /// line at the insertion position; for the + button it draws its hover.
    pub(crate) cross_drop_hint: Option<TabDropTarget>,
    /// Frame number of the spinner (#679). Increases by 1 on every `WM_TIMER`. The modulo is
    /// reduced by [`spinner::arc_start_degrees`](super::spinner::arc_start_degrees).
    pub(crate) spinner_phase: u32,
    /// Whether the `SetTimer` for the spinner is set (#679). Dropped once no tab is loading any
    /// more. It is not set in the first place when animation is disabled
    /// (`SPI_GETCLIENTAREAANIMATION`).
    pub(crate) spinner_timer: bool,
    pub(crate) font: HFONT,
    pub(crate) dpi: u32,
    pub(crate) colors: TabColors,
    pub(crate) tracking_mouse: bool,
    /// The state when a WinEvent was last sent to assistive technology (#1222).
    /// Read and written only by [`accessible::notify_changes`](super::accessible::notify_changes).
    pub(crate) last_a11y: BarSignature,
    /// Version number of the language switch (#1667) (#1437). The accessible name of a tab
    /// translates the color name **in the current locale**, but the change-detection digest folds
    /// in only the pre-translation material (caption and color), so the value would not move if
    /// only the language changed. `apply_accessible_name` (the entry point of the language switch)
    /// advances this and mixes it into the digest. It is a `Cell` because it is advanced through a
    /// `&self` entry.
    pub(crate) locale_epoch: std::cell::Cell<u32>,
}

impl Default for TabState {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            layouts: Vec::new(),
            selected_index: None,
            hover: WindowHoverFade::new(super::HOVER_FADE_TIMER_ID),
            close_hover: WindowHoverFade::new(super::CLOSE_FADE_TIMER_ID),
            pressed_tab_index: None,
            press_origin: None,
            drag: None,
            // Placeholder width at creation (the value `TabControl::new` passes to
            // `CreateWindowExW`). The real size arrives with the first `WM_SIZE`.
            client_width: crate::presentation::constants::layout::TAB_MIN_WIDTH,
            scroll_x: 0,
            geometry: StripGeometry::default(),
            pressed_scroll: None,
            wheel_accum: 0,
            drag_scroll_timer: false,
            drag_hover_tab: None,
            drag_switch_timer: false,
            drag_hover_pt: POINT::default(),
            pressed_new_tab: false,
            menu_target: None,
            cross_drop_hint: None,
            spinner_phase: 0,
            spinner_timer: false,
            font: HFONT::default(),
            // The real DPI is given by `set_dpi` right after creation. 0 would collapse the layout,
            // so start from 100% scale (96).
            dpi: 96,
            colors: TabColors::default(),
            tracking_mouse: false,
            last_a11y: BarSignature::default(),
            locale_epoch: std::cell::Cell::new(0),
        }
    }
}
