use crate::presentation::components::specs::{AddressBarOperation, TreeViewOperation};
use crate::presentation::constants::layout;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IDC_SIZEWE, LoadCursorW, SetCursor};

pub struct MainWindowLayout;

impl MainWindowLayout {
    /// # Safety
    ///
    /// This function is unsafe because it performs Win32 layout operations on a window handle.
    pub unsafe fn layout(_window: HWND, state: &mut WindowState, width: i32, height: i32) {
        // --- Header Layout Parameters (2px consistency) ---
        let top_margin = layout::TOP_MARGIN;
        let side_margin = layout::SIDE_MARGIN;
        let ab_box_height = layout::ADDRESS_BAR_HEIGHT;
        let bridge_margin = layout::BRIDGE_MARGIN;
        let tb_box_height = layout::TOOLBAR_HEIGHT;
        let bottom_margin = layout::BOTTOM_MARGIN;

        let total_header_height =
            top_margin + ab_box_height + bridge_margin + tb_box_height + bottom_margin; // 59px
        // --------------------------------------------------

        // 1. Address Bar (Row 1)
        if let Some(ab) = &state.ui_components.address_bar {
            // Height for ComboBox includes dropdown list
            ab.resize(
                side_margin,
                top_margin,
                width - side_margin * 2,
                ab_box_height * 10,
            );
        }

        // 2. Toolbar (Row 2)
        if let Some(tb) = &mut state.ui_components.toolbar {
            let tb_y = top_margin + ab_box_height + bridge_margin; // 2 + 26 + 2 = 30
            tb.resize(side_margin, tb_y, width - side_margin * 2, tb_box_height);
        }

        let sb_height = layout::STATUS_BAR_HEIGHT;
        let tree_width = if state.layout_state.show_tree_view {
            (width as f32 * state.layout_state.tree_splitter_pos) as i32
        } else {
            0
        };

        // 3. Status Bar
        if let Some(sb) = &state.ui_components.status_bar {
            sb.resize(width, sb_height, height - sb_height);
        }

        // Content Area (ListView/TreeView)
        let gap = layout::SIDE_MARGIN;
        let list_y = total_header_height;
        let list_height = if height > total_header_height + sb_height {
            height - total_header_height - sb_height
        } else {
            0
        };

        if let Some(tv) = &state.tree_view_state.view {
            tv.set_visible(state.layout_state.show_tree_view);
            if state.layout_state.show_tree_view {
                tv.resize(0, list_y, tree_width, list_height);
            }
        }

        // List View Content Area
        let content_x = if state.layout_state.show_tree_view {
            tree_width + gap
        } else {
            0
        };
        let content_width = if width > content_x {
            width - content_x
        } else {
            0
        };

        let pane_count = state.pane_manager.panes.len();
        let tab_height = layout::TAB_CONTROL_HEIGHT;

        if pane_count == 1 {
            let pane = &mut state.pane_manager.panes[0];
            if let Some(tc) = &pane.tab_control {
                tc.resize(content_x, list_y, content_width, tab_height);
            }
            if let Some(lv) = &pane.active_tab().list_view {
                lv.resize(
                    content_x,
                    list_y + tab_height,
                    content_width,
                    list_height - tab_height,
                );
            }
        } else if pane_count == 2 {
            let split_x_rel = (state.layout_state.pane_splitter_pos * content_width as f32) as i32;
            let split_x_abs = content_x + split_x_rel;

            // Left Pane (Pane 0)
            {
                let pane = &mut state.pane_manager.panes[0];
                if let Some(tc) = &pane.tab_control {
                    tc.resize(content_x, list_y, split_x_rel - gap, tab_height);
                }
                if let Some(lv) = &pane.active_tab().list_view {
                    lv.resize(
                        content_x,
                        list_y + tab_height,
                        split_x_rel - gap,
                        list_height - tab_height,
                    );
                }
            }
            // Right Pane (Pane 1)
            {
                let pane = &mut state.pane_manager.panes[1];
                if let Some(tc) = &pane.tab_control {
                    tc.resize(
                        split_x_abs + gap,
                        list_y,
                        content_width - split_x_rel - gap,
                        tab_height,
                    );
                }
                if let Some(lv) = &pane.active_tab().list_view {
                    lv.resize(
                        split_x_abs + gap,
                        list_y + tab_height,
                        content_width - split_x_rel - gap,
                        list_height - tab_height,
                    );
                }
            }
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
        let count = state.pane_manager.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        let gap = layout::SIDE_MARGIN;

        let tree_width = if state.layout_state.show_tree_view {
            (width as f32 * state.layout_state.tree_splitter_pos) as i32
        } else {
            0
        };
        let content_x = tree_width + gap;
        let content_width = if width > content_x {
            width - content_x
        } else {
            0
        };

        // Check Tree Splitter
        if state.layout_state.show_tree_view
            && (x - tree_width).abs() < layout::SPLITTER_HIT_TEST_TOLERANCE
        {
            log::info!("[MainWindowLayout] Clicking Tree Splitter");
            state.layout_state.is_dragging_tree_splitter = true;
            unsafe {
                SetCapture(window);
            }
            return true;
        }

        // Check Pane Splitter
        if count == 2 {
            let split_x_rel = (state.layout_state.pane_splitter_pos * content_width as f32) as i32;
            let split_x_abs = content_x + split_x_rel;

            if (x - split_x_abs).abs() < layout::SPLITTER_HIT_TEST_TOLERANCE {
                log::info!("[MainWindowLayout] Clicking Pane Splitter");
                state.layout_state.is_dragging_pane_splitter = true;
                unsafe {
                    SetCapture(window);
                }
                return true;
            }
        }
        log::debug!("[MainWindowLayout] Click not on splitters");
        false
    }

    /// # Safety
    ///
    /// This function is unsafe because it releases Win32 mouse capture.
    pub unsafe fn handle_lbutton_up(_window: HWND, state: &mut WindowState) {
        let mut released = false;
        if state.layout_state.is_dragging_pane_splitter {
            state.layout_state.is_dragging_pane_splitter = false;
            released = true;
        }
        if state.layout_state.is_dragging_tree_splitter {
            state.layout_state.is_dragging_tree_splitter = false;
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
        let count = state.pane_manager.panes.len();

        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(window, &mut rect);
        }
        let width = rect.right - rect.left;
        let gap = layout::SIDE_MARGIN;

        let tree_width = if state.layout_state.show_tree_view {
            (width as f32 * state.layout_state.tree_splitter_pos) as i32
        } else {
            0
        };
        let content_x = tree_width + gap;
        let content_width = if width > content_x {
            width - content_x
        } else {
            0
        };

        let split_x_rel = if count == 2 {
            (state.layout_state.pane_splitter_pos * content_width as f32) as i32
        } else {
            0
        };
        let split_x_abs = content_x + split_x_rel;

        // Cursor change logic
        let near_tree_split = state.layout_state.show_tree_view
            && (x - tree_width).abs() < layout::SPLITTER_HIT_TEST_TOLERANCE;
        let near_pane_split =
            count == 2 && (x - split_x_abs).abs() < layout::SPLITTER_HIT_TEST_TOLERANCE;

        if state.layout_state.is_dragging_pane_splitter
            || state.layout_state.is_dragging_tree_splitter
            || near_tree_split
            || near_pane_split
        {
            unsafe {
                let cursor = LoadCursorW(None, IDC_SIZEWE).unwrap_or_default();
                SetCursor(Some(cursor));
            }
        }

        // Handle Tree Resize
        if state.layout_state.is_dragging_tree_splitter && width > 0 {
            let mut new_pos = x as f32 / width as f32;
            new_pos = new_pos.clamp(0.1, 0.5); // Limit free view to 50% max for sanity
            state.layout_state.tree_splitter_pos = new_pos;
            unsafe {
                let mut rect = RECT::default();
                let _ = GetClientRect(window, &mut rect);
                let w = rect.right - rect.left;
                let h = rect.bottom - rect.top;
                Self::layout(window, state, w, h);
            }
        }

        // Handle Pane Resize
        if state.layout_state.is_dragging_pane_splitter && content_width > 0 {
            // Rel position relative to content area
            let rel_x = x - content_x; // x relative to content start
            let mut new_pos = rel_x as f32 / content_width as f32;
            new_pos = new_pos.clamp(0.1, 0.9);
            state.layout_state.pane_splitter_pos = new_pos;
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
