use super::pane_layout::{PaneLayoutStrategy, dual::DualPaneLayout, single::SinglePaneLayout};
use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
use crate::presentation::components::specs::{BreadcrumbBarOperation, ToolbarOperation};
use crate::presentation::constants::layout;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, GetClientRect, HDWP, IDC_SIZEWE,
    LoadCursorW, SM_CXVSCROLL, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor,
};

pub struct MainWindowLayout;

/// Minimum width of the preview pane (96 DPI logical px). The splitter cannot shrink it below
/// this (#796).
const PREVIEW_MIN_WIDTH_PX: i32 = 220;

/// The boundaries that split horizontally the region between the header and the status bar.
/// **The layout and the splitter hit test look at this one calculation only** (#1747).
///
/// At every boundary, **`gap` worth of the parent's client pixels is exposed** between the
/// left and right child windows. The boundary has no independent splitter window; it is hit
/// tested with the parent's mouse messages (#796), so if the children touch with no gap, neither
/// `WM_MOUSEMOVE` nor `WM_LBUTTONDOWN` reaches the parent, and even though the hit-test code
/// exists it is **unreachable from a real mouse**. The preview boundary was exactly that: the
/// width is persisted but could not be changed by dragging (#1747). The tree boundary worked
/// because it was exposed from the start by `content_x = tree_width + gap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentSplit {
    /// Effective width of the preview pane. 0 means hidden (and there is no boundary).
    preview_width: i32,
    /// The x of the preview boundary = the left edge of the preview host. The exposed band runs
    /// from `preview_split_x - gap` up to just before `preview_split_x`.
    preview_split_x: i32,
    /// The width available to the tree and the file list (what remains after excluding the
    /// preview width and the boundary margin).
    work_width: i32,
    tree_width: i32,
    content_x: i32,
    content_width: i32,
}

impl ContentSplit {
    /// The only way to build it. It does not touch Win32, so it can be unit tested. `gap` /
    /// `preview_width` are in physical px.
    fn new(
        width: i32,
        gap: i32,
        preview_width: i32,
        show_tree_view: bool,
        tree_splitter_pos: f32,
    ) -> Self {
        let preview_split_x = width - preview_width;
        // Trim the working width by the boundary only while the preview is shown. Trimming it
        // when hidden would leave a useless band at the right edge.
        let work_width = if preview_width > 0 {
            (preview_split_x - gap).max(0)
        } else {
            width.max(0)
        };

        let tree_width = if show_tree_view {
            (work_width as f32 * tree_splitter_pos) as i32
        } else {
            0
        };
        // When there is no tree there is no boundary either, so no margin is taken (the layout
        // and the hit test had disagreed, #1747).
        let content_x = if show_tree_view { tree_width + gap } else { 0 };
        let content_width = (work_width - content_x).max(0);

        Self {
            preview_width,
            preview_split_x,
            work_width,
            tree_width,
            content_x,
            content_width,
        }
    }

    /// The x of the pane boundary in dual-pane mode.
    fn pane_split_x(&self, pane_splitter_pos: f32) -> i32 {
        self.content_x + (pane_splitter_pos * self.content_width as f32) as i32
    }
}

impl MainWindowLayout {
    /// The effective physical width that the preview pane reserves. Returns a width only when the
    /// display is ON and the host has been created; otherwise 0. **It is re-clamped every time
    /// against the current client width `total_width`** (#796): the upper limit is 70% of the
    /// width and the lower limit is 220 logical px (as far as available). Even if the saved
    /// width is large, or the window was widened and then shrunk, or it is restored on a small
    /// monitor, `preview_width > width` does not occur, which prevents the accident where the
    /// host x goes negative and `work_width` becomes 0 so that the tree and the file list
    /// disappear. The layout and the splitter hit test share this same effective width, so the
    /// boundary cannot go off screen and become impossible to bring back with the splitter.
    fn preview_pane_width(state: &WindowState, total_width: i32) -> i32 {
        // When shown in a separate window (#1443), no dock is reserved — the host is inside the
        // separate window, and the file list uses the full width of the main window.
        if !(state.ui.layout_state.preview_visible && state.ui.ui_components.preview_host.is_some())
            || state.ui.layout_state.preview_floating
        {
            return 0;
        }
        let theme = &state.ui.theme_state.theme;
        let desired = theme.scale(state.ui.layout_state.preview_width_px);
        let hi = (total_width * 7 / 10).max(0);
        let lo = theme.scale(PREVIEW_MIN_WIDTH_PX).min(hi);
        desired.clamp(lo, hi)
    }

    /// Draws the boundaries from the current state and the client width. Both the layout and the
    /// hit test go through here (#1747).
    fn content_split(state: &WindowState, width: i32) -> ContentSplit {
        let preview_width = Self::preview_pane_width(state, width);
        let theme = &state.ui.theme_state.theme;
        ContentSplit::new(
            width,
            theme.scale(layout::SIDE_MARGIN),
            preview_width,
            state.ui.layout_state.show_tree_view,
            state.ui.layout_state.tree_splitter_pos,
        )
    }

    /// # Safety
    ///
    /// This function is unsafe because it performs Win32 layout operations on a window handle.
    pub unsafe fn layout(_window: HWND, state: &mut WindowState, width: i32, height: i32) {
        // Create a DeferWindowPos handle
        let mut hdwp = unsafe { BeginDeferWindowPos(10).unwrap_or_default() };

        let header_height = unsafe { Self::layout_header(&mut hdwp, state, width) };
        let sb_height = unsafe { Self::layout_status_bar(&mut hdwp, state, width, height) };
        unsafe { Self::layout_content(&mut hdwp, state, width, height, header_height, sb_height) };

        let _ = unsafe { EndDeferWindowPos(hdwp) };

        // The COMBOBOX height is settled when the placement is committed (`EndDeferWindowPos`),
        // so the breadcrumb is fitted after that (#2609).
        Self::sync_breadcrumb_height(state, width);
    }

    /// Places the breadcrumb bar again at the same height as the visible part of the COMBOBOX
    /// that it swaps with in edit mode (#2609).
    ///
    /// **The visible part of the COMBOBOX does not match the value given to
    /// `CB_SETITEMHEIGHT`.** During placement it returns the given value plus the border (39+6=45
    /// at 144dpi), but when `EndDeferWindowPos` commits and the font is swapped (`WM_SETFONT`) it
    /// goes back to a value derived from the text height (32+6=38) (measured). So the real size
    /// is read after committing. The callers are the end of the layout and the theme application
    /// (`apply_theme_all`) that swaps the address bar font. Even with the same rectangle, the
    /// placement and the layout calculation are redone (both are called infrequently, and it is
    /// not worth the trouble of skipping them with a comparison).
    pub(crate) fn sync_breadcrumb_height(state: &mut WindowState, width: i32) {
        let theme = &state.ui.theme_state.theme;
        let ab_height = theme.scale(layout::ADDRESS_BAR_HEIGHT - layout::ADDRESS_BAR_INNER_TRIM);
        let side_margin = theme.scale(layout::SIDE_MARGIN);
        let ab_y = theme.scale(layout::TOP_MARGIN);
        let dpi = theme.dpi;
        let visible = state
            .ui
            .ui_components
            .address_bar
            .as_ref()
            .and_then(|ab| ab.visible_height());
        if let Some(bc) = &mut state.ui.ui_components.breadcrumb_bar {
            bc.set_dpi(dpi);
            bc.resize(
                side_margin,
                ab_y,
                width - side_margin * 2,
                breadcrumb_height(ab_height, visible),
            );
        }
    }

    unsafe fn layout_header(hdwp: &mut HDWP, state: &mut WindowState, width: i32) -> i32 {
        let theme = &state.ui.theme_state.theme;
        let top_margin = theme.scale(layout::TOP_MARGIN);
        let side_margin = theme.scale(layout::SIDE_MARGIN);

        // Define the "effective height" of each reference part. The constants and the summing
        // formula are consolidated in `constants::layout` because they are shared with the Mica
        // frame extension (#822).
        let ab_height = theme.scale(layout::ADDRESS_BAR_HEIGHT - layout::ADDRESS_BAR_INNER_TRIM);
        let tb_height = theme.scale(layout::TOOLBAR_HEIGHT - layout::TOOLBAR_INNER_TRIM);

        let bridge_gap = theme.scale(layout::HEADER_ROW_GAP);

        // Fix the Y coordinate of each component in order (to prevent accumulated error)
        let ab_y = top_margin;
        let tb_y = ab_y + ab_height + bridge_gap;

        // The total height of the band. It goes through the `WindowState` accessor (so that the
        // shrinkage when the toolbar is hidden is derived from the same single formula as the
        // band's fill and the Mica extension amount; #1505).
        let show_toolbar = state.ui.layout_state.show_toolbar;
        let total_header_height = state.header_band_height();

        // The Y coordinate of the folder bar row (#1431). When the command bar is not shown, the
        // whole row is closed up (the same as `header_band_height` dropping it together with the
        // row spacing).
        let show_folder_bar = state.ui.layout_state.show_folder_bar;
        let fb_y = if show_toolbar {
            tb_y + tb_height + bridge_gap
        } else {
            tb_y
        };
        let fb_height = theme.scale(layout::FOLDER_BAR_HEIGHT);

        // 1. Address Bar
        if let Some(ab) = &state.ui.ui_components.address_bar {
            let dropdown_height = theme.scale(200);
            ab.set_item_height(-1, ab_height);

            *hdwp = unsafe {
                DeferWindowPos(
                    *hdwp,
                    ab.get_handle(),
                    None,
                    side_margin,
                    ab_y,
                    width - side_margin * 2,
                    dropdown_height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .unwrap_or(*hdwp)
            };
        }

        // 1b. The Breadcrumb Bar (#676) is overlaid on the same rectangle as the address bar. To
        // match its height to the real size of the COMBOBOX, it is placed by
        // [`Self::sync_breadcrumb_height`] after the placement is committed (#2609). Which of the
        // two is shown is decided by OmnibarMode, so the visibility is not touched here.

        // 2. Toolbar (shown / hidden since #1505)
        //
        // As with the tree (`layout_content`), the visibility switch is done here with
        // `ShowWindow`. When hidden, it is not placed either — there is no need to move it out of
        // the band, and moving only the position while hidden makes it appear for a moment at the
        // previous place the next time it is shown. The windows to hide are
        // [`Self::band_windows`] (a named function so that DriveBar is not missed).
        if let Some(tb) = &mut state.ui.ui_components.toolbar {
            let cmd = if show_toolbar { SW_SHOW } else { SW_HIDE };
            let targets = Self::band_windows(tb.as_ref());
            // When showing, place first and then show (so that one frame is not shown at the
            // old position).
            if show_toolbar {
                tb.resize(side_margin, tb_y, width - side_margin * 2, tb_height);
            }
            for h in targets.into_iter().flatten() {
                let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::ShowWindow(h, cmd) };
            }
        }

        // 3. The folder bar (#1431). Same practice as the toolbar: when showing, place first and
        // then show, and when hiding, do not place.
        if let Some(fb) = &mut state.ui.ui_components.folder_bar {
            if show_folder_bar {
                fb.resize(side_margin, fb_y, width - side_margin * 2, fb_height);
            }
            fb.set_visible(show_folder_bar);
        }

        total_header_height
    }

    /// The windows that get `ShowWindow` when the toolbar's visibility is toggled (#1505).
    ///
    /// **Hiding only the band does not make DriveBar disappear.** DriveBar (#832) is not a child
    /// of the command bar but a **child of the parent (the main window) = a sibling of the
    /// band**, laid over the band (`Toolbar::new` creates it with `DriveBar::new(parent, ..)`.
    /// This comes from the constraint of #822 that, to pass Mica through to the band, a GDI
    /// child cannot be placed inside the band). If only the band is hidden, just the drive combo
    /// is left behind on the shrunken band and overlaps the address bar row (this actually
    /// happened in the real-machine verification of #1505).
    ///
    /// The delegation is not put in a default method of `ToolbarOperation` for the same reason as
    /// `apply_accessible_name` — if the delegation itself is mapped to the implementation side
    /// (both production and the mock), the caller can no longer drop it. Instead this is made a
    /// named function, and `the_band_hides_the_drive_bar_too` ensures that **both are included
    /// in the target**.
    pub(crate) fn band_windows(tb: &dyn ToolbarOperation) -> [Option<HWND>; 2] {
        [
            Some(tb.get_handle()),
            tb.get_drive_bar().map(|db| db.get_handle()),
        ]
    }

    unsafe fn layout_status_bar(
        hdwp: &mut HDWP,
        state: &WindowState,
        width: i32,
        height: i32,
    ) -> i32 {
        let theme = &state.ui.theme_state.theme;
        // 0 if hidden (#1505). The content extends downward by that amount.
        let sb_height = state.status_bar_band_height();
        let visible = state.ui.layout_state.show_status_bar;
        if let Some(sb) = &state.ui.ui_components.status_bar {
            let cmd = if visible { SW_SHOW } else { SW_HIDE };
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::ShowWindow(sb.get_handle(), cmd)
            };

            // While hidden, neither the rebuilding of the parts nor the placement is done (moving
            // only the position while hidden makes it appear for a moment at the previous place
            // the next time it is shown).
            if visible {
                // Reserve the cloud icon display area at the right edge.
                // The required width is calculated on the cloud_status_icons side according to
                // the number of icons (px). SB_GETRECT.right of the last part returns a value
                // that excludes the size grip width, so unless that amount is added to the
                // reservation, the leftmost icon is cut off.
                let grip = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, theme.dpi) };
                let icon_area = CloudStatusIcons::required_width_px(theme.dpi) + grip;
                let mut pt0 = width - icon_area;
                if pt0 < 100 {
                    pt0 = 100;
                }
                sb.set_parts(&[pt0, -1]);
                sb.set_part_owner_draw(1);

                *hdwp = unsafe {
                    DeferWindowPos(
                        *hdwp,
                        sb.get_handle(),
                        None,
                        0,
                        height - sb_height,
                        width,
                        sb_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .unwrap_or(*hdwp)
                };
            }
        }
        sb_height
    }

    unsafe fn layout_content(
        hdwp: &mut HDWP,
        state: &mut WindowState,
        width: i32,
        height: i32,
        header_height: i32,
        sb_height: i32,
    ) {
        let split = Self::content_split(state, width);
        let list_y = header_height;
        let list_height = if height > header_height + sb_height {
            height - header_height - sb_height
        } else {
            0
        };

        // #795: Reserve the preview pane at the right edge. A width is taken only when the display
        // is ON and the host has been created, and the tree / file list are fitted into the
        // working width (`work_width`) after subtracting the preview and the boundary margin. The
        // width has already been re-clamped against the current client width (#796,
        // `preview_pane_width`). The placement and the visibility switch of the host are done
        // directly here (a child window independent of the DeferWindowPos batch).
        //
        // **When hiding, take the focus back (#1362).** Since #1362 the pane can hold focus, so if
        // the preview is closed while the body is clicked, or crushed to width 0 with the
        // splitter, the window holding the focus gets `SW_HIDE` and the focus goes to **no one**
        // (`GetFocus()` becomes NULL, and keys do not arrive until somewhere is clicked next).
        // This is the merge point of "hide", so both the toggle and the splitter are caught in
        // this one place. It is handled the same way as `set_pane_mode` returning from a closing
        // pane to the file list.
        //
        // **Do not touch it while it is moved to a separate window (#1443).** The host's parent is
        // the separate window, and the placement is handled by that window's `WM_SIZE`. Hiding it
        // here would make the content of the separate window disappear.
        let mut hand_back_focus = false;
        let floating = state.ui.ui_components.preview_window.is_some();
        if let Some(host) = state
            .ui
            .ui_components
            .preview_host
            .as_mut()
            .filter(|_| !floating)
        {
            if split.preview_width > 0 {
                host.set_bounds(
                    split.preview_split_x,
                    list_y,
                    split.preview_width,
                    list_height,
                );
                host.set_visible(true);
            } else {
                if host.is_visible() {
                    let focus = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
                    hand_back_focus = host.focus_kind(focus).is_some();
                }
                host.set_visible(false);
            }
        }
        if hand_back_focus {
            crate::presentation::windows::window_state::LayoutController::restore_listview_focus(
                state,
            );
        }

        if let Some(tv) = &state.ui.tree_view_state.view {
            let cmd = if state.ui.layout_state.show_tree_view {
                SW_SHOW
            } else {
                SW_HIDE
            };
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::ShowWindow(tv.get_handle(), cmd)
            };

            if state.ui.layout_state.show_tree_view {
                *hdwp = unsafe {
                    DeferWindowPos(
                        *hdwp,
                        tv.get_handle(),
                        None,
                        0,
                        list_y,
                        split.tree_width,
                        list_height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                    .unwrap_or(*hdwp)
                };
            }
        }

        unsafe {
            Self::layout_panes(
                hdwp,
                state,
                split.content_x,
                split.content_width,
                list_y,
                list_height,
            );
        }
        // The drop target for carrying a tab to the right edge to make it dual-pane (#1497). As
        // with the pane placement (`SinglePaneLayout` / `DualPaneLayout`), it is the surface
        // lowered by the height of the tab band.
        let tab_height = state.ui.theme_state.theme.scale(layout::TAB_CONTROL_HEIGHT);
        state.ui.layout_state.pane_content_rect = RECT {
            left: split.content_x,
            top: list_y + tab_height,
            right: split.content_x + split.content_width,
            bottom: (list_y + list_height).max(list_y + tab_height),
        };
    }

    /// Whether the point `pt` (client coordinates) to which a tab was carried is the drop target
    /// for making it dual-pane (#1497).
    ///
    /// The **right 1/4** of the file list surface `area`. A new pane always appears on the right
    /// (the left and right of the panes are fixed by ID), so only the right edge accepts it. The
    /// width is not halved so that a drag that merely slid down from the band, meant as a
    /// reorder, is not taken as making it dual-pane.
    pub(crate) fn split_drop_zone(area: RECT, pt: windows::Win32::Foundation::POINT) -> bool {
        let width = area.right - area.left;
        if width <= 0 || area.bottom <= area.top {
            return false;
        }
        let zone_left = area.right - width / 4;
        (zone_left..area.right).contains(&pt.x) && (area.top..area.bottom).contains(&pt.y)
    }

    /// The range that the **file list** of the new (right) pane occupies when made dual-pane (the
    /// mark of #1497). The left edge uses the same formula as the right pane of `DualPaneLayout`
    /// ([`ContentSplit::pane_split_x`] + the boundary margin `gap`), and the top edge is below
    /// the tab band. `area` is [`LayoutState::pane_content_rect`].
    ///
    /// [`LayoutState::pane_content_rect`]:
    ///     crate::presentation::windows::window_state::LayoutState::pane_content_rect
    pub(crate) fn split_preview_rect(area: RECT, pane_splitter_pos: f32, gap: i32) -> RECT {
        let width = (area.right - area.left).max(0);
        RECT {
            left: (area.left + (pane_splitter_pos * width as f32) as i32 + gap).min(area.right),
            ..area
        }
    }

    /// The boundary margin (physical px). Passed to `gap` of [`Self::split_preview_rect`]. The
    /// same value as the placement (`content_split` / `DualPaneLayout`).
    pub(crate) fn pane_gap(state: &WindowState) -> i32 {
        state.ui.theme_state.theme.scale(layout::SIDE_MARGIN)
    }

    unsafe fn layout_panes(
        hdwp: &mut HDWP,
        state: &mut WindowState,
        content_x: i32,
        content_width: i32,
        list_y: i32,
        list_height: i32,
    ) {
        let pane_count = state.ui.pane_manager.panes.len();
        let strategy: Box<dyn PaneLayoutStrategy> = if pane_count == 2 {
            Box::new(DualPaneLayout)
        } else {
            Box::new(SinglePaneLayout)
        };

        unsafe {
            strategy.layout(hdwp, state, content_x, content_width, list_y, list_height);
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 mouse button capture and raw pointer operations.
    pub unsafe fn handle_lbutton_down(
        window: HWND,
        state: &mut WindowState,
        x: i32,
        _y: i32,
    ) -> bool {
        let count = state.ui.pane_manager.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        // The boundary is derived from the same calculation as layout_content (#1747).
        let split = Self::content_split(state, width);
        let tolerance = state
            .ui
            .theme_state
            .theme
            .scale(layout::SPLITTER_HIT_TEST_TOLERANCE);

        // Check Preview Splitter (the left boundary of the preview pane at the right edge, #796).
        if split.preview_width > 0 && (x - split.preview_split_x).abs() < tolerance {
            state.ui.layout_state.is_dragging_preview_splitter = true;
            unsafe {
                SetCapture(window);
            }
            return true;
        }

        // Check Tree Splitter
        if state.ui.layout_state.show_tree_view && (x - split.tree_width).abs() < tolerance {
            state.ui.layout_state.is_dragging_tree_splitter = true;
            unsafe {
                SetCapture(window);
            }
            return true;
        }

        // Check Pane Splitter
        if count == 2 {
            let split_x_abs = split.pane_split_x(state.ui.layout_state.pane_splitter_pos);

            if (x - split_x_abs).abs() < tolerance {
                state.ui.layout_state.is_dragging_pane_splitter = true;
                unsafe {
                    SetCapture(window);
                }
                return true;
            }
        }
        false
    }

    /// # Safety
    ///
    /// This function is unsafe because it releases Win32 mouse capture.
    pub unsafe fn handle_lbutton_up(_window: HWND, state: &mut WindowState) {
        let mut released = false;
        if state.ui.layout_state.is_dragging_pane_splitter {
            state.ui.layout_state.is_dragging_pane_splitter = false;
            released = true;
        }
        if state.ui.layout_state.is_dragging_tree_splitter {
            state.ui.layout_state.is_dragging_tree_splitter = false;
            released = true;
        }
        if state.ui.layout_state.is_dragging_preview_splitter {
            state.ui.layout_state.is_dragging_preview_splitter = false;
            released = true;
        }

        if released {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 mouse movement and coordinate transformations.
    pub unsafe fn handle_mouse_move(window: HWND, state: &mut WindowState, x: i32, _y: i32) {
        let count = state.ui.pane_manager.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        // The boundary is derived from the same calculation as layout_content (#1747).
        let split = Self::content_split(state, width);
        let theme = &state.ui.theme_state.theme;
        let dpi = theme.dpi() as i32;
        let tolerance = theme.scale(layout::SPLITTER_HIT_TEST_TOLERANCE);

        let split_x_abs = if count == 2 {
            split.pane_split_x(state.ui.layout_state.pane_splitter_pos)
        } else {
            split.content_x
        };

        // Cursor change logic
        let near_tree_split =
            state.ui.layout_state.show_tree_view && (x - split.tree_width).abs() < tolerance;
        let near_pane_split = count == 2 && (x - split_x_abs).abs() < tolerance;
        let near_preview_split =
            split.preview_width > 0 && (x - split.preview_split_x).abs() < tolerance;

        if state.ui.layout_state.is_dragging_pane_splitter
            || state.ui.layout_state.is_dragging_tree_splitter
            || state.ui.layout_state.is_dragging_preview_splitter
            || near_tree_split
            || near_pane_split
            || near_preview_split
        {
            unsafe {
                let cursor = LoadCursorW(None, IDC_SIZEWE).unwrap_or_default();
                SetCursor(Some(cursor));
            }
        }

        // Handle Tree Resize
        if state.ui.layout_state.is_dragging_tree_splitter && split.work_width > 0 {
            let mut new_pos = x as f32 / split.work_width as f32;
            // Upper limit 50% (so that the tree does not crush the file list). The range is
            // shared with the restore from config (#1420).
            new_pos = new_pos.clamp(layout::TREE_SPLITTER_MIN, layout::TREE_SPLITTER_MAX);
            state.ui.layout_state.tree_splitter_pos = new_pos;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }

        // Handle Pane Resize
        if state.ui.layout_state.is_dragging_pane_splitter && split.content_width > 0 {
            // Rel position relative to content area
            let rel_x = x - split.content_x; // x relative to content start
            let mut new_pos = rel_x as f32 / split.content_width as f32;
            new_pos = new_pos.clamp(layout::PANE_SPLITTER_MIN, layout::PANE_SPLITTER_MAX);
            state.ui.layout_state.pane_splitter_pos = new_pos;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }

        // Handle Preview Resize (#796): the width is taken from the right edge to x and held in
        // logical px. This is the inverse of the definition of the boundary x
        // (`ContentSplit::preview_split_x` = `width - preview_width`). It is clamped with 70% of
        // the window width as the upper limit and `PREVIEW_MIN_WIDTH_PX` as the lower limit.
        if state.ui.layout_state.is_dragging_preview_splitter && width > 0 {
            let max_phys = (width * 7 / 10).max(1);
            let new_phys = (width - x).clamp(0, max_phys);
            let new_logical = (new_phys * 96 / dpi.max(1)).max(PREVIEW_MIN_WIDTH_PX);
            state.ui.layout_state.preview_width_px = new_logical;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }
    }
}

/// The height of the breadcrumb bar (#2609). If the real height of the COMBOBOX's visible part is
/// available, it matches that, and a value exceeding the row height (`ab_height`) is truncated so
/// that it does not stick out of the row. If it cannot be obtained, the row height.
fn breadcrumb_height(ab_height: i32, combo_visible: Option<i32>) -> i32 {
    combo_visible
        .filter(|&h| h > 0)
        .map_or(ab_height, |h| h.min(ab_height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> RECT {
        RECT {
            left: 100,
            top: 50,
            right: 500,
            bottom: 450,
        }
    }

    fn pt(x: i32, y: i32) -> windows::Win32::Foundation::POINT {
        windows::Win32::Foundation::POINT { x, y }
    }

    /// The drop target is only the right 1/4 of the file list surface (#1497). The left 3/4,
    /// outside the surface, and the height of the tab band (above the surface) are not accepted.
    #[test]
    fn split_drop_zone_accepts_only_the_right_quarter() {
        // 1/4 of width 400 = 100 → x is 400..500.
        assert!(MainWindowLayout::split_drop_zone(area(), pt(400, 60)));
        assert!(MainWindowLayout::split_drop_zone(area(), pt(499, 449)));
        assert!(!MainWindowLayout::split_drop_zone(area(), pt(399, 200)));
        assert!(!MainWindowLayout::split_drop_zone(area(), pt(500, 200)));
        assert!(!MainWindowLayout::split_drop_zone(area(), pt(450, 49)));
        assert!(!MainWindowLayout::split_drop_zone(area(), pt(450, 450)));
        assert!(!MainWindowLayout::split_drop_zone(
            RECT::default(),
            pt(0, 0)
        ));
    }

    /// The mark runs from the left edge of the right pane in dual-pane mode (`pane_split_x` + the
    /// margin) to the right edge.
    #[test]
    fn split_preview_rect_starts_at_pane_split() {
        let rect = MainWindowLayout::split_preview_rect(area(), 0.5, 2);
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (302, 50, 500, 450)
        );
        let split = ContentSplit::new(400, 0, 0, false, 0.0);
        assert_eq!(
            MainWindowLayout::split_preview_rect(
                RECT {
                    left: split.content_x,
                    right: split.content_x + split.content_width,
                    ..area()
                },
                0.37,
                0
            )
            .left,
            split.pane_split_x(0.37),
            "should be the same formula as the pane boundary"
        );
    }

    #[test]
    fn breadcrumb_height_follows_the_combobox_visible_height() {
        // Measured at 144dpi (visible part 38 with 39 specified). Align the bottom of the island
        // with the COMBOBOX.
        assert_eq!(breadcrumb_height(39, Some(38)), 38);
        // When it cannot be obtained, the row height.
        assert_eq!(breadcrumb_height(39, None), 39);
        assert_eq!(breadcrumb_height(39, Some(0)), 39);
        // Even a COMBOBOX taller than the row (large font) does not stick out into the row below
        // the band.
        assert_eq!(breadcrumb_height(39, Some(45)), 39);
    }

    /// DriveBar is included in the targets that hide the toolbar (#1505).
    ///
    /// DriveBar is a **sibling** of the band, not its child, so hiding only `tb.get_handle()`
    /// leaves the drive combo behind on the shrunken band. This accident happened once on a real
    /// machine, so it is pinned down here.
    #[test]
    fn the_band_hides_the_drive_bar_too() {
        use crate::tests::mocks::MockToolbar;

        let bar = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(1));
        let drive = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(2));
        let mut toolbar = MockToolbar::new();
        toolbar.handle = bar;
        toolbar.drive_bar.handle = drive;

        let targets: Vec<HWND> = MainWindowLayout::band_windows(&toolbar)
            .into_iter()
            .flatten()
            .collect();

        assert_eq!(
            targets,
            vec![bar, drive],
            "both the band and DriveBar are targets of the visibility switch (DriveBar is a sibling of the band)"
        );
    }

    /// Even an implementation without DriveBar (when its creation failed) keeps the band alone as
    /// a target (#1505).
    #[test]
    fn the_band_still_hides_itself_without_a_drive_bar() {
        use crate::presentation::components::specs::DriveBarOperation;

        struct BarOnly(HWND);
        impl ToolbarOperation for BarOnly {
            fn get_handle(&self) -> HWND {
                self.0
            }
            fn set_focus(&self) {}
            fn get_drive_bar(&self) -> Option<&dyn DriveBarOperation> {
                None
            }
            fn resize(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn apply_theme(
                &mut self,
                _: crate::presentation::theme::CommandBarColors,
                _: crate::presentation::theme::DriveBarColors,
                _: crate::presentation::components::popup_menu::MenuPopupStyle,
                _: u32,
                _: windows::Win32::Graphics::Gdi::HFONT,
            ) {
            }
            fn set_command_context(
                &mut self,
                _: crate::presentation::command_registry::CommandContext,
            ) {
            }
            fn overflow_items(
                &self,
            ) -> Vec<crate::presentation::components::toolbar::commands::OverflowItem> {
                Vec::new()
            }
            fn set_layout(
                &mut self,
                _: crate::presentation::components::toolbar::commands::CommandBarLayout,
            ) {
            }
        }

        let bar = HWND(std::ptr::null_mut::<std::ffi::c_void>().wrapping_add(1));
        let targets: Vec<HWND> = MainWindowLayout::band_windows(&BarOnly(bar))
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(targets, vec![bar]);
    }

    /// The same conversion as `Theme::scale` (`theme.rs`). Provided to build boundaries while
    /// varying the DPI.
    fn scaled(value: i32, dpi: i32) -> i32 {
        value * dpi / 96
    }

    fn split_at(dpi: i32, width: i32, preview_width: i32, show_tree_view: bool) -> ContentSplit {
        ContentSplit::new(
            width,
            scaled(layout::SIDE_MARGIN, dpi),
            preview_width,
            show_tree_view,
            0.25,
        )
    }

    const DPIS: [i32; 4] = [96, 120, 144, 192];

    /// **The parent window's client pixels are exposed** at the preview boundary (the substance of
    /// #1747).
    ///
    /// If the right edge of the file list is at the same x as the left edge of the host, only
    /// child windows are in that band and neither `WM_MOUSEMOVE` nor `WM_LBUTTONDOWN` reaches the
    /// parent, i.e. even though the hit-test code exists it cannot be reached from a real mouse.
    /// That is why this **looks at "whether a gap is open", not at the width value**.
    #[test]
    fn the_preview_boundary_exposes_a_band_of_the_parent_window() {
        for dpi in DPIS {
            let gap = scaled(layout::SIDE_MARGIN, dpi);
            let split = split_at(dpi, 1600, scaled(320, dpi), true);

            assert!(gap > 0, "dpi={dpi}: a gap of 0 cannot make a band");
            assert_eq!(
                split.content_x + split.content_width,
                split.preview_split_x - gap,
                "dpi={dpi}: the file list's right edge touches the preview boundary (the mouse does not reach the parent)"
            );
        }
    }

    /// Every x in the exposed band falls within the boundary's hit test (there is no x that cannot
    /// be grabbed because the band is too wide).
    #[test]
    fn every_x_in_the_exposed_band_hits_the_preview_splitter() {
        for dpi in DPIS {
            let gap = scaled(layout::SIDE_MARGIN, dpi);
            let tolerance = scaled(layout::SPLITTER_HIT_TEST_TOLERANCE, dpi);
            let split = split_at(dpi, 1600, scaled(320, dpi), true);

            for x in (split.preview_split_x - gap)..split.preview_split_x {
                assert!(
                    (x - split.preview_split_x).abs() < tolerance,
                    "dpi={dpi}: x={x} of the exposed band is outside the hit range (pixels that cannot be grabbed remain)"
                );
            }
        }
    }

    /// The tree boundary's exposed band is `SIDE_MARGIN` as before (it does not disappear as
    /// collateral of fixing the preview side).
    #[test]
    fn the_tree_boundary_keeps_its_exposed_band() {
        for dpi in DPIS {
            let gap = scaled(layout::SIDE_MARGIN, dpi);
            let split = split_at(dpi, 1600, scaled(320, dpi), true);

            assert_eq!(
                split.content_x - split.tree_width,
                gap,
                "dpi={dpi}: the tree boundary's band changed"
            );
        }
    }

    /// If the preview is hidden there is no boundary at all, so no margin is taken at the right
    /// edge.
    #[test]
    fn a_hidden_preview_pane_takes_no_margin() {
        let split = split_at(144, 1600, 0, true);

        assert_eq!(split.work_width, 1600);
        assert_eq!(split.content_x + split.content_width, 1600);
    }

    /// If the tree is hidden, the file list starts at the left edge.
    ///
    /// Only the hit-test side used `tree_width + gap` (`gap` even without a tree), so the pane
    /// boundary determination disagreed with the layout. The boundary calculation is now a single
    /// one, so the values agree too (#1747).
    #[test]
    fn a_hidden_tree_view_starts_the_content_at_the_left_edge() {
        let split = split_at(144, 1600, scaled(320, 144), false);

        assert_eq!(split.tree_width, 0);
        assert_eq!(split.content_x, 0);
        assert_eq!(split.content_width, split.work_width);
    }

    /// Dragging puts the boundary back on the x that was pointed at (it round-trips with the
    /// inverse `width - x` in `handle_mouse_move`).
    #[test]
    fn dragging_to_an_x_puts_the_boundary_back_on_that_x() {
        let width = 1600;
        for x in [500, 900, 1277] {
            let preview_width = width - x; // new_phys in handle_mouse_move
            let split = ContentSplit::new(width, 3, preview_width, true, 0.25);

            assert_eq!(
                split.preview_split_x, x,
                "the boundary is off the drag position"
            );
        }
    }

    /// Even widening the preview to the upper limit (70% of the client width) does not make the
    /// file list disappear.
    #[test]
    fn the_widest_preview_pane_still_leaves_room_for_the_list() {
        for dpi in DPIS {
            let width = 1600;
            let split = split_at(dpi, width, width * 7 / 10, true);

            assert!(
                split.content_width > 0,
                "dpi={dpi}: the file list has no width left (nothing to grab either)"
            );
        }
    }

    /// While shown in a separate window (#1443), no dock is reserved. Fails when: the file list
    /// stays narrow even with the separate window.
    #[test]
    fn the_dock_has_no_width_while_floating() {
        use crate::presentation::components::preview_host::{PreviewColors, PreviewHost};
        use crate::presentation::theme::{AccentColors, ColorTokens};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;

        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("message-only parent window");
        let colors =
            PreviewColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), false);
        let mut state = create_test_state();
        state.ui.ui_components.preview_host =
            Some(PreviewHost::create(parent, colors).expect("preview host"));
        state.ui.layout_state.preview_visible = true;

        assert!(MainWindowLayout::preview_pane_width(&state, 1600) > 0);
        state.ui.layout_state.preview_floating = true;
        assert_eq!(MainWindowLayout::preview_pane_width(&state, 1600), 0);

        state.ui.ui_components.preview_host = None;
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }
}
